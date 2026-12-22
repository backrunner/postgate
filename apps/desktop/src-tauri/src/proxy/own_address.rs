//! Requests aimed at PostGate itself instead of at another server.
//!
//! Opening the proxy's own address in a browser shows how to set up a device
//! and offers the CA certificate. Anything else sent there would loop forever.

use crate::proxy::dns::CachingDnsResolver;
use crate::proxy::error_page::escape_html;
use crate::proxy::handler::{build_box_response, ProxyContext};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::Response;
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use url::Host;

const CERTIFICATE_PATH: &str = "/postgate-ca.crt";

/// Why PostGate does not send a request on.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub status: u16,
    pub message: String,
}

impl ProxyContext {
    /// Check that `target_url` neither leads back to this proxy nor lets
    /// another device reach PostGate's debug and MCP servers. Those trust
    /// connections from this computer, which is where the proxy connects from.
    pub(crate) async fn refuse_target(&self, target_url: &str, client_ip: &str) -> Option<Refusal> {
        let url = url::Url::parse(target_url).ok()?;
        let port = url.port_or_known_default()?;

        // Compare ports first: they rarely match, and names need a DNS lookup.
        let is_proxy = port == self.listen_port.load(Ordering::Relaxed);
        if !is_proxy && !self.is_private_port(port).await {
            return None;
        }
        if !is_this_computer(url.host()?, &self.dns_resolver).await {
            return None;
        }
        if is_proxy {
            return Some(Refusal {
                status: 508,
                message: format!(
                    "Proxy loop detected: target '{target_url}' is the PostGate proxy itself"
                ),
            });
        }
        let is_local_client = client_ip.parse().is_ok_and(is_own_ip);
        (!is_local_client).then(|| Refusal {
            status: 403,
            message: format!(
                "'{target_url}' belongs to PostGate and is only available on the computer running it"
            ),
        })
    }

    async fn is_private_port(&self, port: u16) -> bool {
        port == self.app_state.debug_port_fast()
            || self
                .app_state
                .mcp_runtime
                .read()
                .await
                .as_ref()
                .is_some_and(|mcp| mcp.port == port)
    }

    /// Answer a browser that opened the proxy's own address.
    pub(crate) async fn own_page(
        &self,
        method: &str,
        url: &str,
    ) -> Option<Response<BoxBody<Bytes, hyper::Error>>> {
        if !matches!(method, "GET" | "HEAD") {
            return None;
        }
        let url = url::Url::parse(url).ok()?;
        if url.port_or_known_default()? != self.listen_port.load(Ordering::Relaxed)
            || !matches!(url.path(), "/" | CERTIFICATE_PATH | "/favicon.ico")
            || !is_this_computer(url.host()?, &self.dns_resolver).await
        {
            return None;
        }

        let builder = Response::builder().header("cache-control", "no-store");
        let (builder, body) = match url.path() {
            "/" => (
                builder.header("content-type", "text/html; charset=utf-8"),
                setup_page(url.host_str()?, url.port_or_known_default()?),
            ),
            CERTIFICATE_PATH => (
                builder
                    // iOS and Android offer to install this type.
                    .header("content-type", "application/x-x509-ca-cert")
                    .header(
                        "content-disposition",
                        "attachment; filename=\"postgate-ca.crt\"",
                    ),
                self.ca.read().get_ca_pem().to_string(),
            ),
            _ => (builder.status(404), String::new()),
        };
        Some(build_box_response(
            builder,
            Full::new(Bytes::from(body))
                .map_err(|_| unreachable!())
                .boxed(),
        ))
    }
}

/// Whether a connection to `host` ends up on this computer.
async fn is_this_computer(host: Host<&str>, dns: &CachingDnsResolver) -> bool {
    match host {
        Host::Ipv4(ip) => is_own_ip(ip.into()),
        Host::Ipv6(ip) => is_own_ip(ip.into()),
        Host::Domain(name) => match dns.resolve_ips(name).await {
            Ok(ips) => ips.iter().copied().any(is_own_ip),
            Err(_) => false,
        },
    }
}

fn is_own_ip(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback()
        || ip.is_unspecified()
        || if_addrs::get_if_addrs()
            .is_ok_and(|interfaces| interfaces.iter().any(|interface| interface.ip() == ip))
}

fn setup_page(host: &str, port: u16) -> String {
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>PostGate proxy</title>
  <style>
    :root {{ color-scheme: light dark; --line: #d4d4d8; --muted: #71717a; }}
    @media (prefers-color-scheme: dark) {{ :root {{ --line: #3f3f46; --muted: #a1a1aa; }} }}
    body {{
      max-width: 560px; margin: 0 auto; padding: 32px 20px;
      font: 15px/1.6 system-ui, -apple-system, "Segoe UI", sans-serif;
    }}
    h1 {{ margin: 0 0 16px; font-size: 24px; }}
    li {{ margin-bottom: 14px; }}
    code {{ font-family: ui-monospace, Menlo, Consolas, monospace; }}
    a.button {{
      display: inline-block; margin: 6px 0; padding: 8px 14px;
      border: 1px solid var(--line); border-radius: 6px; color: inherit; text-decoration: none;
    }}
    .muted {{ color: var(--muted); font-size: 13px; }}
  </style>
</head>
<body>
  <h1>PostGate proxy is running</h1>
  <ol>
    <li>In this device's Wi-Fi settings, set the HTTP proxy to server <code>{host}</code>,
      port <code>{port}</code>.</li>
    <li>To inspect HTTPS, install the PostGate certificate:<br>
      <a class="button" href="{CERTIFICATE_PATH}">Download certificate</a></li>
    <li><strong>iPhone and iPad:</strong> install the profile in Settings &rsaquo; General &rsaquo;
      VPN &amp; Device Management, then turn it on in General &rsaquo; About &rsaquo;
      Certificate Trust Settings.<br>
      <strong>Android:</strong> search the settings for &ldquo;CA certificate&rdquo; and install the
      file. Many apps ignore certificates that you install yourself.</li>
  </ol>
  <p class="muted">Only install the certificate on devices you use for testing. Remove it and turn
    the proxy off when you are done.</p>
</body>
</html>"#,
        host = escape_html(host),
    )
}
