//! Unified request forwarding module
//!
//! This module handles forwarding requests to upstream servers with support for:
//! - Protocol conversion (HTTP <-> HTTPS)
//! - Whistle-compatible path forwarding
//! - All protocol combinations (HTTP/1.1, HTTP/2, HTTPS)

use crate::error::{PostGateError, Result};
use crate::proxy::body::{collect_body, CapturedBody, MAX_BODY_SIZE};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use url::Url;

use super::tls::{create_tls_connector, parse_server_name};

/// Target URL information parsed from rule action
#[derive(Debug, Clone)]
pub struct ForwardTarget {
    /// Target scheme (http or https)
    pub scheme: String,
    /// Target host
    pub host: String,
    /// Target port
    pub port: u16,
    /// Target path (from the rule, e.g., /browser)
    pub path: String,
    /// Remaining path to append (from pattern match)
    pub remaining_path: String,
}

impl ForwardTarget {
    /// Parse a target URL string and remaining path into ForwardTarget
    ///
    /// # Arguments
    /// * `target` - Target URL like "http://127.0.0.1:3000/browser", "[::1]:8080", or "127.0.0.1:3000"
    /// * `remaining_path` - Remaining path from pattern match (e.g., "/page/1?id=123")
    /// * `original_scheme` - Original request scheme (http/https/ws/wss) as fallback
    pub fn parse(target: &str, remaining_path: &str, original_scheme: &str) -> Result<Self> {
        let target = target.trim();
        if target.is_empty()
            || target
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '{' | '}'))
        {
            return Err(PostGateError::Proxy(format!(
                "Invalid target host/URL: '{}'",
                target
            )));
        }

        // Check if target is a full URL (http/https/ws/wss)
        if target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with("ws://")
            || target.starts_with("wss://")
        {
            let url = Url::parse(target)
                .map_err(|e| PostGateError::Proxy(format!("Invalid target URL: {}", e)))?;

            let scheme = url.scheme().to_string();
            let host = url
                .host_str()
                .ok_or_else(|| PostGateError::Proxy("Missing host in target URL".into()))?
                .to_string();
            let default_port = if matches!(scheme.as_str(), "https" | "wss") {
                443
            } else {
                80
            };
            let port = url.port().unwrap_or(default_port);
            let mut path = if url.path() == "/" && !target[scheme.len() + 3..].contains('/') {
                String::new()
            } else {
                url.path().to_string()
            };
            if let Some(query) = url.query() {
                path.push('?');
                path.push_str(query);
            }

            Ok(ForwardTarget {
                scheme,
                host,
                port,
                path,
                remaining_path: remaining_path.to_string(),
            })
        } else {
            // Bare target: `host`, `host:port`, `[::1]`, `[::1]:8080`, or `host:port/subpath`.
            let (authority, subpath) = match target.find('/') {
                Some(idx) => (&target[..idx], &target[idx..]),
                None => (target, ""),
            };
            if authority.is_empty() {
                return Err(PostGateError::Proxy(format!(
                    "Missing host in target: {}",
                    target
                )));
            }

            let is_ws = matches!(original_scheme, "ws" | "wss");
            let orig_secure = matches!(original_scheme, "https" | "wss");

            let (host, port, scheme) = if let Some(rest) = authority.strip_prefix('[') {
                let (ipv6_str, after_bracket) = rest.split_once(']').ok_or_else(|| {
                    PostGateError::Proxy(format!("Unclosed IPv6 bracket in target: {}", target))
                })?;
                if ipv6_str.parse::<std::net::Ipv6Addr>().is_err() {
                    return Err(PostGateError::Proxy(format!(
                        "Invalid IPv6 address in target: {}",
                        target
                    )));
                }
                let host = format!("[{}]", ipv6_str);
                if after_bracket.is_empty() {
                    let port = if orig_secure { 443 } else { 80 };
                    (host, port, original_scheme.to_string())
                } else if let Some(port_str) = after_bracket.strip_prefix(':') {
                    let port: u16 = port_str.parse().map_err(|_| {
                        PostGateError::Proxy(format!("Invalid port in target: {}", target))
                    })?;
                    let scheme = match (is_ws, port == 443) {
                        (true, true) => "wss",
                        (true, false) => "ws",
                        (false, true) => "https",
                        (false, false) => "http",
                    };
                    (host, port, scheme.to_string())
                } else {
                    return Err(PostGateError::Proxy(format!(
                        "Invalid authority after IPv6 bracket in target: {}",
                        target
                    )));
                }
            } else if let Some((host_part, port_str)) = authority.rsplit_once(':') {
                if host_part.contains(':') {
                    // Unbracketed IPv6 literal like `::1` (no port)
                    if authority.parse::<std::net::Ipv6Addr>().is_ok() {
                        let port = if orig_secure { 443 } else { 80 };
                        (
                            format!("[{}]", authority),
                            port,
                            original_scheme.to_string(),
                        )
                    } else {
                        return Err(PostGateError::Proxy(format!(
                            "Invalid IPv6/port target: {}",
                            target
                        )));
                    }
                } else {
                    let port: u16 = port_str.parse().map_err(|_| {
                        PostGateError::Proxy(format!("Invalid port in target: {}", target))
                    })?;
                    // Bare host:port → default to HTTP/WS (local dev server), HTTPS/WSS only for 443.
                    let scheme = match (is_ws, port == 443) {
                        (true, true) => "wss",
                        (true, false) => "ws",
                        (false, true) => "https",
                        (false, false) => "http",
                    };
                    (host_part.to_string(), port, scheme.to_string())
                }
            } else {
                let port = if orig_secure { 443 } else { 80 };
                (authority.to_string(), port, original_scheme.to_string())
            };

            let candidate = ForwardTarget {
                scheme,
                host,
                port,
                path: subpath.to_string(),
                remaining_path: remaining_path.to_string(),
            };
            // Validate constructed URL upfront so invalid hostnames never panic hyper::Request::builder.
            Url::parse(&candidate.build_url()).map_err(|e| {
                PostGateError::Proxy(format!("Invalid forward target '{}': {}", target, e))
            })?;
            Ok(candidate)
        }
    }

    /// Build the final URL for the request (omitting default `:80` / `:443`
    /// ports so HTTP `Host` / H2 `:authority` / request signatures match standard clients).
    pub fn build_url(&self) -> String {
        let formatted_host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let is_default_port = (matches!(self.scheme.as_str(), "http" | "ws") && self.port == 80)
            || (matches!(self.scheme.as_str(), "https" | "wss") && self.port == 443);

        let base = if is_default_port {
            format!("{}://{}", self.scheme, formatted_host)
        } else {
            format!("{}://{}:{}", self.scheme, formatted_host, self.port)
        };

        // Join target path and remaining path
        let full_path = join_paths(&self.path, &self.remaining_path);

        format!("{}{}", base, full_path)
    }

    /// Parse IP literal from `self.host` (stripping `[` `]` brackets if IPv6).
    pub fn target_ip(&self) -> Option<std::net::IpAddr> {
        let bare = self
            .host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(&self.host);
        bare.parse().ok()
    }

    /// Build the path for HTTP/1.1 requests (just path, no host)
    pub fn build_path(&self) -> String {
        join_paths(&self.path, &self.remaining_path)
    }

    /// Check if this target requires HTTPS
    pub fn is_https(&self) -> bool {
        self.scheme == "https"
    }
}

/// Apply request-side URL rewrites from `urlParams://` and
/// `pathReplace://`/`urlReplace://` to an already resolved absolute upstream
/// URL. Host rewrites happen first via `ForwardTarget`; this final pass keeps
/// all proxy entry points aligned.
pub fn apply_request_url_modifications(
    base_url: &str,
    path: Option<&str>,
    query_params: Option<&str>,
) -> Result<String> {
    if path.is_none() && query_params.is_none() {
        return Ok(base_url.to_string());
    }

    let mut url = Url::parse(base_url)
        .map_err(|e| PostGateError::Proxy(format!("Invalid upstream URL {}: {}", base_url, e)))?;

    if let Some(path) = path {
        let (path_part, query_from_path) = path.split_once('?').unwrap_or((path, ""));
        let normalized_path = if path_part.is_empty() {
            "/".to_string()
        } else if path_part.starts_with('/') {
            path_part.to_string()
        } else {
            format!("/{}", path_part)
        };
        url.set_path(&normalized_path);

        // `pathReplace://` normally targets only the path, but accepting a
        // replacement that includes `?query` makes `urlReplace://` useful too.
        if !query_from_path.is_empty() && query_params.is_none() {
            url.set_query(Some(query_from_path));
        }
    }

    if let Some(query_params) = query_params {
        if query_params.is_empty() {
            url.set_query(None);
        } else {
            url.set_query(Some(query_params));
        }
    }

    Ok(url.to_string())
}

pub fn path_and_query_from_url(uri: &str) -> Option<String> {
    let url = Url::parse(uri).ok()?;
    let mut path = url.path().to_string();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    Some(path)
}

/// Join two paths whistle-style
///
/// Examples:
/// - ("/browser", "/page/1") -> "/browser/page/1"
/// - ("/browser/", "/page/1") -> "/browser/page/1"
/// - ("/browser", "?id=123") -> "/browser?id=123"
/// - ("", "/page/1") -> "/page/1"
/// - ("/browser?a=1", "/page?b=2") -> "/browser/page?a=1&b=2"
fn join_paths(base: &str, remaining: &str) -> String {
    if let Some((base_path, base_query)) = base.split_once('?') {
        let joined = join_paths(base_path, remaining);
        let joined = if joined.starts_with('/') {
            joined
        } else {
            format!("/{joined}")
        };
        // The target's own parameters come first, as in Whistle.
        return match joined.split_once('?') {
            Some((path, query)) => format!("{path}?{base_query}&{query}"),
            None => format!("{joined}?{base_query}"),
        };
    }
    if base.is_empty() {
        if remaining.is_empty() {
            return "/".to_string();
        }
        if !remaining.starts_with('/') && !remaining.starts_with('?') {
            return format!("/{}", remaining);
        }
        return remaining.to_string();
    }

    if remaining.is_empty() {
        if base.is_empty() {
            return "/".to_string();
        }
        return base.to_string();
    }

    // Handle query string in remaining
    if remaining.starts_with('?') {
        return format!("{}{}", base.trim_end_matches('/'), remaining);
    }

    // Join with single slash
    let base_trimmed = base.trim_end_matches('/');
    let remaining_trimmed = remaining.trim_start_matches('/');

    format!("{}/{}", base_trimmed, remaining_trimmed)
}

/// Forward a request to the target, handling protocol conversion
///
/// This is the main entry point for all forwarding, supporting:
/// - HTTP -> HTTP
/// - HTTP -> HTTPS
/// - HTTPS -> HTTP
/// - HTTPS -> HTTPS
pub async fn forward_request(
    method: hyper::Method,
    target: &ForwardTarget,
    headers: &std::collections::HashMap<String, String>,
    body: Bytes,
) -> Result<(Response<()>, CapturedBody)> {
    if target.is_https() {
        forward_https(method, target, headers, body).await
    } else {
        forward_http(method, target, headers, body).await
    }
}

/// Forward request to HTTP target
async fn forward_http(
    method: hyper::Method,
    target: &ForwardTarget,
    headers: &std::collections::HashMap<String, String>,
    body: Bytes,
) -> Result<(Response<()>, CapturedBody)> {
    // Connect to upstream
    let addr = format!("{}:{}", target.host, target.port);
    let stream = TcpStream::connect(&addr)
        .await
        .map_err(|e| PostGateError::Proxy(format!("Failed to connect to {}: {}", addr, e)))?;
    let _ = stream.set_nodelay(true);

    let io = TokioIo::new(stream);

    // Create HTTP connection
    let (mut sender, conn) = hyper::client::conn::http1::handshake::<_, Full<Bytes>>(io)
        .await
        .map_err(|e| PostGateError::Proxy(format!("HTTP handshake error: {}", e)))?;

    // Spawn connection driver
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::debug!("HTTP connection error: {}", e);
        }
    });

    // Build request with target path
    let uri = target.build_path();
    let mut builder = Request::builder().method(method).uri(&uri);

    // Copy headers, updating Host header
    for (key, value) in headers {
        let key_lower = key.to_lowercase();
        if key_lower == "host" {
            // Update host header to target host
            let host_value = if target.port == 80 {
                target.host.clone()
            } else {
                format!("{}:{}", target.host, target.port)
            };
            builder = builder.header("host", host_value);
        } else {
            if let (Ok(name), Ok(value)) = (
                hyper::header::HeaderName::from_bytes(key.as_bytes()),
                hyper::header::HeaderValue::from_str(value),
            ) {
                builder = builder.header(name, value);
            }
        }
    }

    let req = builder
        .body(Full::new(body))
        .map_err(|e| PostGateError::Proxy(format!("Failed to build request: {}", e)))?;

    // Send request
    let resp = sender
        .send_request(req)
        .await
        .map_err(|e| PostGateError::Proxy(format!("HTTP request error: {}", e)))?;

    // Collect response body
    let (parts, incoming) = resp.into_parts();
    let response_body = collect_body(incoming, MAX_BODY_SIZE)
        .await
        .map_err(|e| PostGateError::Proxy(format!("Failed to read response: {}", e)))?;
    let resp_without_body = Response::from_parts(parts, ());

    Ok((resp_without_body, response_body))
}

/// Forward request to HTTPS target
async fn forward_https(
    method: hyper::Method,
    target: &ForwardTarget,
    headers: &std::collections::HashMap<String, String>,
    body: Bytes,
) -> Result<(Response<()>, CapturedBody)> {
    // Connect to upstream
    let addr = format!("{}:{}", target.host, target.port);
    let stream = TcpStream::connect(&addr)
        .await
        .map_err(|e| PostGateError::Proxy(format!("Failed to connect to {}: {}", addr, e)))?;
    let _ = stream.set_nodelay(true);

    // TLS handshake with upstream
    let connector = create_tls_connector()?;
    let server_name = parse_server_name(&target.host)?;

    let tls_stream = connector
        .connect(server_name, stream)
        .await
        .map_err(|e| PostGateError::Proxy(format!("TLS connect error: {}", e)))?;

    let io = TokioIo::new(tls_stream);

    // Create HTTP connection
    let (mut sender, conn) = hyper::client::conn::http1::handshake::<_, Full<Bytes>>(io)
        .await
        .map_err(|e| PostGateError::Proxy(format!("HTTPS handshake error: {}", e)))?;

    // Spawn connection driver
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::debug!("HTTPS connection error: {}", e);
        }
    });

    // Build request with target path
    let uri = target.build_path();
    let mut builder = Request::builder().method(method).uri(&uri);

    // Copy headers, updating Host header
    for (key, value) in headers {
        let key_lower = key.to_lowercase();
        if key_lower == "host" {
            // Update host header to target host
            let host_value = if target.port == 443 {
                target.host.clone()
            } else {
                format!("{}:{}", target.host, target.port)
            };
            builder = builder.header("host", host_value);
        } else {
            if let (Ok(name), Ok(value)) = (
                hyper::header::HeaderName::from_bytes(key.as_bytes()),
                hyper::header::HeaderValue::from_str(value),
            ) {
                builder = builder.header(name, value);
            }
        }
    }

    let req = builder
        .body(Full::new(body))
        .map_err(|e| PostGateError::Proxy(format!("Failed to build request: {}", e)))?;

    // Send request
    let resp = sender
        .send_request(req)
        .await
        .map_err(|e| PostGateError::Proxy(format!("HTTPS request error: {}", e)))?;

    // Collect response body
    let (parts, incoming) = resp.into_parts();
    let response_body = collect_body(incoming, MAX_BODY_SIZE)
        .await
        .map_err(|e| PostGateError::Proxy(format!("Failed to read response: {}", e)))?;
    let resp_without_body = Response::from_parts(parts, ());

    Ok((resp_without_body, response_body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_join_paths() {
        assert_eq!(join_paths("/browser", "/page/1"), "/browser/page/1");
        assert_eq!(join_paths("/browser/", "/page/1"), "/browser/page/1");
        assert_eq!(join_paths("/browser", "page/1"), "/browser/page/1");
        assert_eq!(join_paths("/browser", "?id=123"), "/browser?id=123");
        assert_eq!(join_paths("", "/page/1"), "/page/1");
        assert_eq!(join_paths("/browser", ""), "/browser");
        assert_eq!(join_paths("", ""), "/");
    }

    #[test]
    fn test_forward_target_parse_full_url() {
        let target =
            ForwardTarget::parse("http://127.0.0.1:3000/browser", "/page/1?id=123", "https")
                .unwrap();

        assert_eq!(target.scheme, "http");
        assert_eq!(target.host, "127.0.0.1");
        assert_eq!(target.port, 3000);
        assert_eq!(target.path, "/browser");
        assert_eq!(target.remaining_path, "/page/1?id=123");
        assert_eq!(
            target.build_url(),
            "http://127.0.0.1:3000/browser/page/1?id=123"
        );
    }

    #[test]
    fn test_forward_target_parse_host_only() {
        // Bare host:port should default to HTTP, not inherit HTTPS
        let target = ForwardTarget::parse("127.0.0.1:3000", "/api/users", "https").unwrap();

        assert_eq!(target.scheme, "http");
        assert_eq!(target.host, "127.0.0.1");
        assert_eq!(target.port, 3000);
        assert_eq!(target.path, "");
        assert_eq!(target.remaining_path, "/api/users");
        assert_eq!(target.build_url(), "http://127.0.0.1:3000/api/users");
    }

    #[test]
    fn test_forward_target_bare_host_port443_keeps_https() {
        // Port 443 should use HTTPS
        let target = ForwardTarget::parse("example.com:443", "/api", "https").unwrap();

        assert_eq!(target.scheme, "https");
    }

    #[test]
    fn test_forward_target_bare_host_no_port_keeps_original() {
        // No port → inherit original scheme
        let target = ForwardTarget::parse("example.com", "/api", "https").unwrap();

        assert_eq!(target.scheme, "https");
        assert_eq!(target.port, 443);
    }

    #[test]
    fn test_forward_target_localhost_8080_uses_http() {
        // localhost:8080 from HTTPS context should use HTTP (the TLS bug fix)
        let target = ForwardTarget::parse("localhost:8080", "/x/cover/page.html", "https").unwrap();

        assert_eq!(target.scheme, "http");
        assert_eq!(target.host, "localhost");
        assert_eq!(target.port, 8080);
        assert!(!target.is_https());
    }

    #[test]
    fn test_forward_target_https_to_http() {
        // Rule: https://v.qq.com/biu/u/history/ http://127.0.0.1:3000/browser
        // Request: https://v.qq.com/biu/u/history/page/1?id=123
        // Remaining: /page/1?id=123
        // Expected: http://127.0.0.1:3000/browser/page/1?id=123

        let target =
            ForwardTarget::parse("http://127.0.0.1:3000/browser", "/page/1?id=123", "https")
                .unwrap();

        assert!(!target.is_https());
        assert_eq!(
            target.build_url(),
            "http://127.0.0.1:3000/browser/page/1?id=123"
        );
    }

    #[test]
    fn test_forward_target_exact_match_no_remaining() {
        // Rule: https://v.qq.com/biu/u/history/ http://127.0.0.1:3000/browser
        // Request: https://v.qq.com/biu/u/history/
        // Remaining: "" (empty)
        // Expected: http://127.0.0.1:3000/browser

        let target = ForwardTarget::parse("http://127.0.0.1:3000/browser", "", "https").unwrap();

        assert_eq!(target.build_url(), "http://127.0.0.1:3000/browser");
    }

    #[test]
    fn test_apply_request_url_modifications_path_and_query() {
        let url = apply_request_url_modifications(
            "https://example.com/api/users?debug=false",
            Some("/v2/users"),
            Some("debug=true&cache=off"),
        )
        .unwrap();

        assert_eq!(url, "https://example.com/v2/users?debug=true&cache=off");
    }

    #[test]
    fn test_apply_request_url_modifications_empty_query_removes_query() {
        let url =
            apply_request_url_modifications("https://example.com/api?debug=true", None, Some(""))
                .unwrap();

        assert_eq!(url, "https://example.com/api");
    }

    #[test]
    fn test_forward_target_ipv6_default_ports_and_validation() {
        let v6_no_port = ForwardTarget::parse("[::1]", "/v1", "http").unwrap();
        assert_eq!(v6_no_port.host, "[::1]");
        assert_eq!(v6_no_port.port, 80);
        assert_eq!(v6_no_port.build_url(), "http://[::1]/v1");

        let v6_port = ForwardTarget::parse("[::1]:8080/sub", "/v1", "https").unwrap();
        assert_eq!(v6_port.scheme, "http");
        assert_eq!(v6_port.host, "[::1]");
        assert_eq!(v6_port.port, 8080);
        assert_eq!(v6_port.build_url(), "http://[::1]:8080/sub/v1");

        let https_default = ForwardTarget::parse("example.com", "/api", "https").unwrap();
        assert_eq!(https_default.build_url(), "https://example.com/api");

        // Unexpanded `{var}` or whitespace must return Err instead of panicking Request::builder
        assert!(ForwardTarget::parse("{unset_host}", "/api", "http").is_err());
        assert!(ForwardTarget::parse("bad host:80", "/api", "http").is_err());
    }
}
