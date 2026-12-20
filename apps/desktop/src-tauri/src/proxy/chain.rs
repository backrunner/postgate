//! Upstream proxy chaining with connection pooling, streaming responses,
//! proper HTTPS-proxy TLS wrapping, and pipelined CONNECT byte preservation.
//!
//! Supports whistle's `proxy://`, `http-proxy://`, `https-proxy://`, and
//! `socks://` (SOCKS4/SOCKS5) rules.

use crate::error::{PostGateError, Result};
use crate::proxy::body::{collect_body, CapturedBody, MAX_BODY_SIZE};
use crate::proxy::dns::CachingDnsResolver;
use crate::proxy::tls::{create_tls_connector_with_alpn, parse_server_name};
use crate::proxy::upstream::UpstreamBody;
use crate::rules::{ProxyCreds, UpstreamProxy, UpstreamProxyKind};
use bytes::Bytes;
use dashmap::DashMap;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::SendRequest;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use url::Url;

const PROXY_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const CHAIN_POOL_IDLE_TTL: Duration = Duration::from_secs(30);
const CHAIN_POOL_MAX_PER_KEY: usize = 8;

/// An async stream that yields buffered prefix bytes (read past `\r\n\r\n`
/// during a CONNECT handshake) before delegating reads to `inner`.
struct PrefixedStream<S> {
    prefix: Bytes,
    inner: S,
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.prefix.is_empty() {
            let take = self.prefix.len().min(buf.remaining());
            let chunk = self.prefix.split_to(take);
            buf.put_slice(&chunk);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Pooled keep-alive HTTP/1.1 sender through a specific chained proxy + origin.
struct PooledChainSender {
    sender: SendRequest<UpstreamBody>,
    last_used: Instant,
}

#[derive(Hash, PartialEq, Eq, Clone)]
struct ChainPoolKey {
    kind: u8,
    proxy_host: String,
    proxy_port: u16,
    proxy_auth: Option<(String, String)>,
    /// Empty for plain-HTTP absolute-form requests (which share the proxy socket).
    target_authority: String,
    target_is_https: bool,
}

fn chain_pool() -> &'static DashMap<ChainPoolKey, VecDeque<PooledChainSender>> {
    static POOL: OnceLock<DashMap<ChainPoolKey, VecDeque<PooledChainSender>>> = OnceLock::new();
    POOL.get_or_init(DashMap::new)
}

fn proxy_kind_id(kind: &UpstreamProxyKind) -> u8 {
    match kind {
        UpstreamProxyKind::Http => 1,
        UpstreamProxyKind::Https => 2,
        UpstreamProxyKind::Socks4 => 3,
        UpstreamProxyKind::Socks5 => 4,
    }
}

fn make_pool_key(proxy: &UpstreamProxy, target_authority: String, target_is_https: bool) -> ChainPoolKey {
    ChainPoolKey {
        kind: proxy_kind_id(&proxy.kind),
        proxy_host: proxy.host.to_ascii_lowercase(),
        proxy_port: proxy.port,
        proxy_auth: proxy
            .auth
            .as_ref()
            .map(|c| (c.username.clone(), c.password.clone())),
        target_authority,
        target_is_https,
    }
}

fn checkout_pooled_sender(key: &ChainPoolKey) -> Option<SendRequest<UpstreamBody>> {
    let mut entry = chain_pool().get_mut(key)?;
    let now = Instant::now();
    while let Some(item) = entry.pop_front() {
        if now.duration_since(item.last_used) <= CHAIN_POOL_IDLE_TTL && !item.sender.is_closed() {
            return Some(item.sender);
        }
    }
    None
}

fn return_pooled_sender(key: ChainPoolKey, sender: SendRequest<UpstreamBody>) {
    if sender.is_closed() {
        return;
    }
    let mut entry = chain_pool().entry(key).or_default();
    let now = Instant::now();
    while entry
        .front()
        .is_some_and(|item| now.duration_since(item.last_used) > CHAIN_POOL_IDLE_TTL)
    {
        entry.pop_front();
    }
    if entry.len() < CHAIN_POOL_MAX_PER_KEY {
        entry.push_back(PooledChainSender {
            sender,
            last_used: now,
        });
    }
}

/// Forward a request through an upstream HTTP/HTTPS/SOCKS proxy and collect
/// the response body.
pub async fn forward_via_proxy(
    dns: &CachingDnsResolver,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HashMap<String, String>,
    body: Bytes,
    proxy: &UpstreamProxy,
    timeout_ms: Option<u64>,
) -> Result<(Response<()>, CapturedBody)> {
    let mut header_map = HeaderMap::with_capacity(headers.len());
    for (k, v) in headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.to_ascii_lowercase().as_bytes()),
            HeaderValue::from_str(v),
        ) {
            header_map.append(name, val);
        }
    }
    let upstream_body: UpstreamBody = Full::new(body).map_err(|_| unreachable!()).boxed();

    let fut = async {
        let (parts, incoming) = forward_via_proxy_stream_inner(
            dns,
            method,
            absolute_url,
            &header_map,
            upstream_body,
            proxy,
        )
        .await?;
        let captured = collect_body(incoming, MAX_BODY_SIZE)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Failed to read proxied response: {}", e)))?;
        Ok((Response::from_parts(parts, ()), captured))
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), fut).await {
            Ok(r) => r,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

/// Streaming chained-proxy forwarder: reuses keep-alive proxy tunnels when
/// available and returns `(Parts, Incoming)` immediately on response headers.
pub async fn forward_via_proxy_stream(
    dns: &CachingDnsResolver,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: UpstreamBody,
    proxy: &UpstreamProxy,
    timeout_ms: Option<u64>,
) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
    let fut = forward_via_proxy_stream_inner(dns, method, absolute_url, headers, body, proxy);
    match timeout_ms {
        Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), fut).await {
            Ok(r) => r,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

async fn forward_via_proxy_stream_inner(
    dns: &CachingDnsResolver,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: UpstreamBody,
    proxy: &UpstreamProxy,
) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
    let parsed = Url::parse(absolute_url)
        .map_err(|e| PostGateError::Proxy(format!("Invalid upstream URL: {}", e)))?;
    let target_is_https = parsed.scheme() == "https";
    let target_host = parsed
        .host_str()
        .ok_or_else(|| PostGateError::Proxy("Missing host in URL".into()))?
        .to_string();
    let target_port = parsed
        .port()
        .unwrap_or(if target_is_https { 443 } else { 80 });

    let use_absolute_form =
        matches!(proxy.kind, UpstreamProxyKind::Http | UpstreamProxyKind::Https) && !target_is_https;
    let pool_key = make_pool_key(
        proxy,
        if use_absolute_form {
            String::new()
        } else {
            format!("{}:{}", target_host.to_ascii_lowercase(), target_port)
        },
        target_is_https,
    );

    let req = if use_absolute_form {
        build_absolute_form_request(method, absolute_url, headers, body, proxy)?
    } else {
        build_origin_form_request(method, &parsed, headers, body)?
    };

    // Fast path: reuse an idle keep-alive sender if one is ready.
    if let Some(mut sender) = checkout_pooled_sender(&pool_key) {
        if sender.ready().await.is_ok() {
            match sender.send_request(req).await {
                Ok(resp) => {
                    return_pooled_sender(pool_key, sender);
                    return Ok(resp.into_parts());
                }
                Err(err) => {
                    // Pooled connection went stale — callers cannot re-send a
                    // consumed streaming body, so surface the error cleanly.
                    return Err(PostGateError::Proxy(format!(
                        "Pooled chained proxy request failed: {}",
                        err
                    )));
                }
            }
        }
    }

    // Cold path: open a fresh connection to the proxy (cached DNS + Happy Eyeballs + TCP_NODELAY)
    let mut sender = establish_chained_sender(
        dns,
        proxy,
        &target_host,
        target_port,
        target_is_https,
        use_absolute_form,
    )
    .await?;

    let resp = sender
        .send_request(req)
        .await
        .map_err(|e| PostGateError::Proxy(format!("Chained proxy request failed: {}", e)))?;
    return_pooled_sender(pool_key, sender);
    Ok(resp.into_parts())
}

async fn establish_chained_sender(
    dns: &CachingDnsResolver,
    proxy: &UpstreamProxy,
    target_host: &str,
    target_port: u16,
    target_is_https: bool,
    use_absolute_form: bool,
) -> Result<SendRequest<UpstreamBody>> {
    let tcp = dns
        .connect_tcp(&proxy.host, proxy.port, PROXY_CONNECT_TIMEOUT)
        .await
        .map_err(|e| PostGateError::Proxy(format!("Proxy connect error: {}", e)))?;

    match proxy.kind {
        UpstreamProxyKind::Socks4 | UpstreamProxyKind::Socks5 => {
            let tunneled = match proxy.kind {
                UpstreamProxyKind::Socks5 => {
                    socks5_handshake(tcp, target_host, target_port, proxy.auth.as_ref()).await?
                }
                UpstreamProxyKind::Socks4 => {
                    socks4_handshake(tcp, target_host, target_port, proxy.auth.as_ref()).await?
                }
                _ => unreachable!(),
            };
            if target_is_https {
                let connector = create_tls_connector_with_alpn(&[b"http/1.1"])?;
                let server_name = parse_server_name(target_host)?;
                let tls = connector
                    .connect(server_name, tunneled)
                    .await
                    .map_err(|e| PostGateError::Proxy(format!("TLS over SOCKS failed: {}", e)))?;
                handshake_http1(TokioIo::new(tls)).await
            } else {
                handshake_http1(TokioIo::new(tunneled)).await
            }
        }
        UpstreamProxyKind::Http => {
            if use_absolute_form {
                handshake_http1(TokioIo::new(tcp)).await
            } else {
                let tunneled = connect_tunnel(tcp, proxy, target_host, target_port).await?;
                let connector = create_tls_connector_with_alpn(&[b"http/1.1"])?;
                let server_name = parse_server_name(target_host)?;
                let tls = connector
                    .connect(server_name, tunneled)
                    .await
                    .map_err(|e| PostGateError::Proxy(format!("TLS over proxy failed: {}", e)))?;
                handshake_http1(TokioIo::new(tls)).await
            }
        }
        UpstreamProxyKind::Https => {
            // Wrap the leg to the HTTPS proxy itself in TLS!
            let proxy_connector = create_tls_connector_with_alpn(&[b"http/1.1"])?;
            let proxy_server_name = parse_server_name(&proxy.host)?;
            let proxy_tls = proxy_connector
                .connect(proxy_server_name, tcp)
                .await
                .map_err(|e| PostGateError::Proxy(format!("TLS to HTTPS proxy failed: {}", e)))?;

            if use_absolute_form {
                handshake_http1(TokioIo::new(proxy_tls)).await
            } else {
                let tunneled = connect_tunnel(proxy_tls, proxy, target_host, target_port).await?;
                let target_connector = create_tls_connector_with_alpn(&[b"http/1.1"])?;
                let target_server_name = parse_server_name(target_host)?;
                let target_tls = target_connector
                    .connect(target_server_name, tunneled)
                    .await
                    .map_err(|e| {
                        PostGateError::Proxy(format!("TLS over HTTPS proxy failed: {}", e))
                    })?;
                handshake_http1(TokioIo::new(target_tls)).await
            }
        }
    }
}

async fn handshake_http1<T>(io: TokioIo<T>) -> Result<SendRequest<UpstreamBody>>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (sender, conn) = hyper::client::conn::http1::handshake::<_, UpstreamBody>(io)
        .await
        .map_err(|e| PostGateError::Proxy(format!("Chained HTTP/1 handshake error: {}", e)))?;

    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::debug!("Chained proxy connection ended: {}", e);
        }
    });

    Ok(sender)
}

/// Open an HTTP CONNECT tunnel over any stream (plain TCP or TLS-to-HTTPS-proxy)
/// without discarding pipelined bytes received after `\r\n\r\n`.
async fn connect_tunnel<S>(
    mut stream: S,
    proxy: &UpstreamProxy,
    target_host: &str,
    target_port: u16,
) -> Result<PrefixedStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let formatted_host = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{}]", target_host)
    } else {
        target_host.to_string()
    };
    let authority = format!("{}:{}", formatted_host, target_port);
    let mut req = format!("CONNECT {} HTTP/1.1\r\nHost: {}\r\n", authority, authority);
    if let Some(ref creds) = proxy.auth {
        req.push_str(&proxy_auth_header(creds));
    }
    req.push_str("Proxy-Connection: keep-alive\r\n\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| PostGateError::Proxy(format!("Proxy CONNECT write error: {}", e)))?;
    stream
        .flush()
        .await
        .map_err(|e| PostGateError::Proxy(format!("Proxy CONNECT flush error: {}", e)))?;

    let mut buf = Vec::with_capacity(256);
    let mut tmp = [0u8; 256];
    let header_end = loop {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Proxy CONNECT read error: {}", e)))?;
        if n == 0 {
            return Err(PostGateError::Proxy("Proxy closed during CONNECT".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 8192 {
            return Err(PostGateError::Proxy(
                "Proxy CONNECT response too large".into(),
            ));
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]);
    let status_line = head.lines().next().unwrap_or("");
    let status_code = status_line.split_whitespace().nth(1);
    if status_code != Some("200") {
        return Err(PostGateError::Proxy(format!(
            "Proxy CONNECT rejected: {}",
            status_line
        )));
    }

    let leftover = if header_end < buf.len() {
        Bytes::copy_from_slice(&buf[header_end..])
    } else {
        Bytes::new()
    };

    Ok(PrefixedStream {
        prefix: leftover,
        inner: stream,
    })
}

fn build_absolute_form_request(
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: UpstreamBody,
    proxy: &UpstreamProxy,
) -> Result<Request<UpstreamBody>> {
    let mut builder = Request::builder().method(method).uri(absolute_url);
    for (name, value) in headers.iter() {
        let key = name.as_str();
        if matches!(
            key,
            "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
        ) {
            continue;
        }
        builder = builder.header(name.clone(), value.clone());
    }
    if let Some(ref creds) = proxy.auth {
        let header_value = proxy_auth_header(creds);
        let header_value = header_value.trim_end_matches("\r\n");
        if let Some(colon) = header_value.find(':') {
            let v = header_value[colon + 1..].trim();
            if let Ok(val) = HeaderValue::from_str(v) {
                builder = builder.header("proxy-authorization", val);
            }
        }
    }
    builder
        .body(body)
        .map_err(|e| PostGateError::Proxy(format!("Failed to build proxy request: {}", e)))
}

fn build_origin_form_request(
    method: hyper::Method,
    target_url: &Url,
    headers: &HeaderMap,
    body: UpstreamBody,
) -> Result<Request<UpstreamBody>> {
    let path = target_url.path();
    let query = target_url
        .query()
        .map(|q| format!("?{}", q))
        .unwrap_or_default();
    let uri = format!("{}{}", path, query);
    let host_value = if let Some(port) = target_url.port() {
        format!("{}:{}", target_url.host_str().unwrap_or(""), port)
    } else {
        target_url.host_str().unwrap_or("").to_string()
    };

    let mut builder = Request::builder().method(method).uri(&uri);
    let mut host_sent = false;
    for (name, value) in headers.iter() {
        let key = name.as_str();
        if matches!(
            key,
            "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
        ) {
            continue;
        }
        if key == "host" {
            if let Ok(val) = HeaderValue::from_str(&host_value) {
                builder = builder.header("host", val);
            }
            host_sent = true;
            continue;
        }
        builder = builder.header(name.clone(), value.clone());
    }
    if !host_sent {
        if let Ok(val) = HeaderValue::from_str(&host_value) {
            builder = builder.header("host", val);
        }
    }
    builder
        .body(body)
        .map_err(|e| PostGateError::Proxy(format!("Failed to build tunneled request: {}", e)))
}

fn proxy_auth_header(creds: &ProxyCreds) -> String {
    use base64::Engine;
    let raw = format!("{}:{}", creds.username, creds.password);
    let b64 = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    format!("Proxy-Authorization: Basic {}\r\n", b64)
}

async fn socks5_handshake(
    mut stream: TcpStream,
    target_host: &str,
    target_port: u16,
    auth: Option<&ProxyCreds>,
) -> Result<TcpStream> {
    let greeting: Vec<u8> = if auth.is_some() {
        vec![0x05, 0x02, 0x00, 0x02]
    } else {
        vec![0x05, 0x01, 0x00]
    };
    stream
        .write_all(&greeting)
        .await
        .map_err(|e| PostGateError::Proxy(format!("SOCKS5 greet write: {}", e)))?;

    let mut method_reply = [0u8; 2];
    stream
        .read_exact(&mut method_reply)
        .await
        .map_err(|e| PostGateError::Proxy(format!("SOCKS5 greet read: {}", e)))?;
    if method_reply[0] != 0x05 {
        return Err(PostGateError::Proxy(format!(
            "SOCKS5 bad version: 0x{:02x}",
            method_reply[0]
        )));
    }
    match method_reply[1] {
        0x00 => {}
        0x02 => {
            let Some(creds) = auth else {
                return Err(PostGateError::Proxy(
                    "SOCKS5 server required user/pass but no creds supplied".into(),
                ));
            };
            let ubytes = creds.username.as_bytes();
            let pbytes = creds.password.as_bytes();
            if ubytes.len() > 255 || pbytes.len() > 255 {
                return Err(PostGateError::Proxy(
                    "SOCKS5 user/pass too long (>255 bytes)".into(),
                ));
            }
            let mut buf = Vec::with_capacity(3 + ubytes.len() + pbytes.len());
            buf.push(0x01);
            buf.push(ubytes.len() as u8);
            buf.extend_from_slice(ubytes);
            buf.push(pbytes.len() as u8);
            buf.extend_from_slice(pbytes);
            stream
                .write_all(&buf)
                .await
                .map_err(|e| PostGateError::Proxy(format!("SOCKS5 auth write: {}", e)))?;

            let mut auth_reply = [0u8; 2];
            stream
                .read_exact(&mut auth_reply)
                .await
                .map_err(|e| PostGateError::Proxy(format!("SOCKS5 auth read: {}", e)))?;
            if auth_reply[1] != 0x00 {
                return Err(PostGateError::Proxy(format!(
                    "SOCKS5 auth rejected: status=0x{:02x}",
                    auth_reply[1]
                )));
            }
        }
        0xFF => {
            return Err(PostGateError::Proxy(
                "SOCKS5 server rejected all offered auth methods".into(),
            ));
        }
        other => {
            return Err(PostGateError::Proxy(format!(
                "SOCKS5 unsupported method: 0x{:02x}",
                other
            )));
        }
    }

    let bare_host = target_host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(target_host);
    let mut req = Vec::with_capacity(7 + bare_host.len().max(16));
    req.push(0x05);
    req.push(0x01);
    req.push(0x00);
    match bare_host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            req.push(0x01);
            req.extend_from_slice(&v4.octets());
        }
        Ok(std::net::IpAddr::V6(v6)) => {
            req.push(0x04);
            req.extend_from_slice(&v6.octets());
        }
        Err(_) => {
            let host_bytes = bare_host.as_bytes();
            if host_bytes.len() > 255 {
                return Err(PostGateError::Proxy("SOCKS5 target host >255 bytes".into()));
            }
            req.push(0x03);
            req.push(host_bytes.len() as u8);
            req.extend_from_slice(host_bytes);
        }
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&req)
        .await
        .map_err(|e| PostGateError::Proxy(format!("SOCKS5 connect write: {}", e)))?;

    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .map_err(|e| PostGateError::Proxy(format!("SOCKS5 reply read: {}", e)))?;
    if head[0] != 0x05 {
        return Err(PostGateError::Proxy(format!(
            "SOCKS5 reply bad version: 0x{:02x}",
            head[0]
        )));
    }
    if head[1] != 0x00 {
        return Err(PostGateError::Proxy(format!(
            "SOCKS5 CONNECT rejected: REP=0x{:02x}",
            head[1]
        )));
    }
    match head[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|e| PostGateError::Proxy(format!("SOCKS5 drain v4: {}", e)))?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|e| PostGateError::Proxy(format!("SOCKS5 drain v6: {}", e)))?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .await
                .map_err(|e| PostGateError::Proxy(format!("SOCKS5 drain dom len: {}", e)))?;
            let mut skip = vec![0u8; len[0] as usize + 2];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|e| PostGateError::Proxy(format!("SOCKS5 drain dom: {}", e)))?;
        }
        other => {
            return Err(PostGateError::Proxy(format!(
                "SOCKS5 reply unknown ATYP: 0x{:02x}",
                other
            )));
        }
    }

    Ok(stream)
}

async fn socks4_handshake(
    mut stream: TcpStream,
    target_host: &str,
    target_port: u16,
    auth: Option<&ProxyCreds>,
) -> Result<TcpStream> {
    let userid = auth.map(|a| a.username.as_str()).unwrap_or("");
    let userid_bytes = userid.as_bytes();
    let bare_host = target_host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(target_host);

    if bare_host.parse::<std::net::Ipv6Addr>().is_ok() {
        return Err(PostGateError::Proxy(
            "SOCKS4 does not support IPv6 targets; use socks5://".into(),
        ));
    }

    let mut req = Vec::with_capacity(9 + userid_bytes.len() + bare_host.len());
    req.push(0x04);
    req.push(0x01);
    req.extend_from_slice(&target_port.to_be_bytes());
    if let Ok(v4) = bare_host.parse::<std::net::Ipv4Addr>() {
        req.extend_from_slice(&v4.octets());
        req.extend_from_slice(userid_bytes);
        req.push(0x00);
    } else {
        // SOCKS4a domain extension
        req.extend_from_slice(&[0, 0, 0, 1]);
        req.extend_from_slice(userid_bytes);
        req.push(0x00);
        req.extend_from_slice(bare_host.as_bytes());
        req.push(0x00);
    }

    stream
        .write_all(&req)
        .await
        .map_err(|e| PostGateError::Proxy(format!("SOCKS4 write: {}", e)))?;

    let mut reply = [0u8; 8];
    stream
        .read_exact(&mut reply)
        .await
        .map_err(|e| PostGateError::Proxy(format!("SOCKS4 read: {}", e)))?;
    if reply[0] != 0x00 {
        return Err(PostGateError::Proxy(format!(
            "SOCKS4 reply bad VN: 0x{:02x}",
            reply[0]
        )));
    }
    if reply[1] != 0x5A {
        return Err(PostGateError::Proxy(format!(
            "SOCKS4 CONNECT rejected: CD=0x{:02x}",
            reply[1]
        )));
    }
    Ok(stream)
}
