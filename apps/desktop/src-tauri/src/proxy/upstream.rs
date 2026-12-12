//! Shared upstream HTTP/HTTPS client.
//!
//! Rebuilding a hyper `Client` per request throws away its connection pool and
//! forces a fresh TCP + TLS handshake every time. A single process-wide client
//! can amortize this across all proxied requests and speeds up typical page
//! loads by an order of magnitude.
//!
//! The client uses `hyper-rustls` with ALPN so it will transparently negotiate
//! HTTP/2 or HTTP/1.1 to each upstream and keep separate pools per origin.

use crate::error::{PostGateError, Result};
use crate::proxy::body::{collect_body, CapturedBody, MAX_BODY_SIZE};
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::header::HeaderMap;
use hyper::{Request, Response};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Boxed error type for upstream request bodies so HTTP/1 (`hyper::Error`),
/// HTTP/2 (`h2::Error`), and buffered (`Infallible`) bodies all share one
/// pooled `Client`.
pub type UpstreamBoxError = Box<dyn std::error::Error + Send + Sync>;

/// Boxed body type matching what the proxy forwards. Using a single body type
/// across the proxy lets us store exactly one client.
pub type UpstreamBody = BoxBody<Bytes, UpstreamBoxError>;

/// Handle to a shared hyper client.
pub type SharedClient = Arc<Client<HttpsConnector<HttpConnector>, UpstreamBody>>;

/// Build the shared upstream client with connection pooling enabled.
///
/// * ALPN: advertises `h2` and `http/1.1` so upstreams pick HTTP/2 when they
///   support it. Falls back transparently to HTTP/1.1.
/// * Idle pool timeout is kept modest (30s) to avoid holding many sockets open
///   against dev servers that restart frequently.
pub fn build_upstream_client(
    enable_http2: bool,
    max_idle_per_host: usize,
    idle_timeout: Duration,
) -> SharedClient {
    // Configure the underlying TCP connector with TCP_NODELAY (avoids 40-200ms
    // Nagle/delayed-ACK stalls), TCP keepalive, and connect timeout.
    let mut http = HttpConnector::new();
    http.enforce_http(false);
    http.set_nodelay(true);
    http.set_keepalive(Some(Duration::from_secs(60)));
    http.set_connect_timeout(Some(Duration::from_secs(30)));

    let tls_config = super::tls::build_upstream_tls_config(&[])
        .expect("Failed to initialize upstream rustls ClientConfig");

    let builder = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(tls_config)
        .https_or_http()
        .enable_http1();

    let https = if enable_http2 {
        builder.enable_http2().wrap_connector(http)
    } else {
        builder.wrap_connector(http)
    };

    Arc::new(configure_upstream_client_builder(max_idle_per_host, idle_timeout).build(https))
}

fn configure_upstream_client_builder(
    max_idle_per_host: usize,
    idle_timeout: Duration,
) -> hyper_util::client::legacy::Builder {
    // Connection pool + HTTP/2 tuning:
    // - `timer` is required by hyper's HTTP/2 client ping channel; `pool_timer`
    //   is required by hyper-util for `pool_idle_timeout` to reap idle sockets.
    // - Explicit 1 MiB stream / 4 MiB connection H2 windows eliminate 64 KiB
    //   flow-control stalls from the very first RTT.
    // - `http2_keep_alive_while_idle(false)` pings only while streams are active,
    //   avoiding GOAWAY(ENHANCE_YOUR_CALM) from strict servers on idle sockets.
    let mut client_builder = Client::builder(TokioExecutor::new());
    client_builder
        .timer(TokioTimer::new())
        .pool_timer(TokioTimer::new())
        .pool_idle_timeout(idle_timeout)
        .pool_max_idle_per_host(max_idle_per_host)
        .http2_initial_stream_window_size(1024 * 1024)
        .http2_initial_connection_window_size(4 * 1024 * 1024)
        .http2_keep_alive_interval(Some(Duration::from_secs(30)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(false);
    client_builder
}

/// Forward a request to an absolute URL through the shared client, then
/// collect the response body eagerly. This is the common shape used by all
/// proxy code paths that don't need response streaming.
///
/// `timeout_ms` optionally wraps both the request dispatch and body-collect
/// phases with a tokio timeout — returning `PostGateError::Proxy("timeout")`
/// when exceeded. Used to implement whistle's `timeout://<ms>` rule action.
pub async fn forward_collect(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HashMap<String, String>,
    body: Bytes,
    timeout_ms: Option<u64>,
) -> Result<(Response<()>, CapturedBody)> {
    forward_collect_with_proxy(
        client,
        method,
        absolute_url,
        headers,
        body,
        timeout_ms,
        None,
    )
    .await
}

/// Same as `forward_collect` but routes through an upstream proxy if one
/// was supplied via a `proxy://` / `socks://` rule action.
pub async fn forward_collect_with_proxy(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HashMap<String, String>,
    body: Bytes,
    timeout_ms: Option<u64>,
    upstream_proxy: Option<&crate::rules::UpstreamProxy>,
) -> Result<(Response<()>, CapturedBody)> {
    // When a proxy rule matched we bypass the pooled client entirely because
    // the pool keys on (scheme, host, port) and knows nothing about chained
    // proxies. Performance-critical use cases for chained proxies are rare.
    if let Some(proxy) = upstream_proxy {
        return super::chain::forward_via_proxy(
            method,
            absolute_url,
            headers,
            body,
            proxy,
            timeout_ms,
        )
        .await;
    }

    let req = build_upstream_request(method, absolute_url, headers, body)?;
    let fut = async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Upstream request failed: {}", e)))?;

        let (parts, incoming) = resp.into_parts();
        let captured = collect_body(incoming, MAX_BODY_SIZE)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Failed to read response: {}", e)))?;

        Ok((Response::from_parts(parts, ()), captured))
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(result) => result,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

/// Forward a request to an absolute URL and return the streaming response
/// (parts + unconsumed body) so the caller can either collect or pass through.
/// Used by the TTFB-optimized streaming path.
///
/// `timeout_ms` bounds only the time until response headers arrive — streaming
/// the body itself is unbounded, matching whistle semantics where the timeout
/// covers only upstream responsiveness.
pub async fn forward_stream(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HashMap<String, String>,
    body: Bytes,
    timeout_ms: Option<u64>,
) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
    let req = build_upstream_request(method, absolute_url, headers, body)?;
    let fut = async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Upstream request failed: {}", e)))?;
        Ok(resp.into_parts())
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(result) => result,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

/// Build a boxed-body request targeting an absolute URL, filtering out
/// hop-by-hop headers that confuse pooled HTTP/2 connections.
fn build_upstream_request(
    method: hyper::Method,
    absolute_url: &str,
    headers: &HashMap<String, String>,
    body: Bytes,
) -> Result<Request<UpstreamBody>> {
    let mut builder = Request::builder().method(method).uri(absolute_url);

    // `Connection`/`Transfer-Encoding`/`Upgrade` are hop-by-hop; forwarding
    // them into a pooled h2 connection triggers stream resets. `Host` is
    // unnecessary — hyper derives it from the absolute URI.
    for (k, v) in headers {
        let key_lower = k.to_lowercase();
        if matches!(
            key_lower.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-connection"
                | "transfer-encoding"
                | "upgrade"
                | "host"
        ) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            hyper::header::HeaderName::from_bytes(key_lower.as_bytes()),
            hyper::header::HeaderValue::from_str(v),
        ) {
            builder = builder.header(name, value);
        }
    }

    builder
        .body(Full::new(body).map_err(|_| unreachable!()).boxed())
        .map_err(|e| PostGateError::Proxy(format!("Failed to build upstream request: {}", e)))
}

/// Like [`build_upstream_request`] but takes a full `HeaderMap` so multi-value
/// headers (`cookie` over h2, repeated client headers) reach the upstream
/// with their original cardinality intact. Used by the header-preserving
/// forwarding path introduced to fix lost cookies.
fn build_upstream_request_from_headermap(
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Request<UpstreamBody>> {
    build_upstream_request_from_headermap_body(
        method,
        absolute_url,
        headers,
        Full::new(body).map_err(|_| unreachable!()).boxed(),
    )
}

fn build_upstream_request_from_headermap_body(
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: UpstreamBody,
) -> Result<Request<UpstreamBody>> {
    let mut req = Request::builder()
        .method(method)
        .uri(absolute_url)
        .body(body)
        .map_err(|e| PostGateError::Proxy(format!("Failed to build upstream request: {}", e)))?;

    // Copy headers directly so multi-value entries (e.g. several `cookie` or
    // `via` header lines) are preserved. The caller is responsible for
    // having already stripped hop-by-hop headers via
    // `proxy::headers::build_forward_request_headers`.
    {
        let dst = req.headers_mut();
        for (name, value) in headers.iter() {
            dst.append(name.clone(), value.clone());
        }
    }

    Ok(req)
}

fn build_upstream_request_from_owned_headermap_body(
    method: hyper::Method,
    absolute_url: &str,
    headers: HeaderMap,
    body: UpstreamBody,
) -> Result<Request<UpstreamBody>> {
    let mut req = Request::builder()
        .method(method)
        .uri(absolute_url)
        .body(body)
        .map_err(|e| PostGateError::Proxy(format!("Failed to build upstream request: {}", e)))?;

    *req.headers_mut() = headers;
    Ok(req)
}

pub async fn forward_collect_owned_headermap_body(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: HeaderMap,
    body: UpstreamBody,
    timeout_ms: Option<u64>,
) -> Result<(Response<()>, CapturedBody)> {
    let req = build_upstream_request_from_owned_headermap_body(method, absolute_url, headers, body)?;
    let fut = async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Upstream request failed: {}", e)))?;

        let (parts, incoming) = resp.into_parts();
        let captured = collect_body(incoming, MAX_BODY_SIZE)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Failed to read response: {}", e)))?;

        Ok((Response::from_parts(parts, ()), captured))
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(result) => result,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

pub async fn forward_stream_owned_headermap_body(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: HeaderMap,
    body: UpstreamBody,
    timeout_ms: Option<u64>,
) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
    let req = build_upstream_request_from_owned_headermap_body(method, absolute_url, headers, body)?;
    let fut = async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Upstream request failed: {}", e)))?;
        Ok(resp.into_parts())
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(result) => result,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

pub async fn forward_collect_headermap_body(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: UpstreamBody,
    timeout_ms: Option<u64>,
) -> Result<(Response<()>, CapturedBody)> {
    let req = build_upstream_request_from_headermap_body(method, absolute_url, headers, body)?;
    let fut = async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Upstream request failed: {}", e)))?;

        let (parts, incoming) = resp.into_parts();
        let captured = collect_body(incoming, MAX_BODY_SIZE)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Failed to read response: {}", e)))?;

        Ok((Response::from_parts(parts, ()), captured))
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(result) => result,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

/// Forward a request using a caller-provided `HeaderMap`, then collect the
/// response body eagerly. This is the multi-value-preserving counterpart to
/// `forward_collect`.
pub async fn forward_collect_headermap(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: Bytes,
    timeout_ms: Option<u64>,
) -> Result<(Response<()>, CapturedBody)> {
    let req = build_upstream_request_from_headermap(method, absolute_url, headers, body)?;
    let fut = async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Upstream request failed: {}", e)))?;

        let (parts, incoming) = resp.into_parts();
        let captured = collect_body(incoming, MAX_BODY_SIZE)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Failed to read response: {}", e)))?;

        Ok((Response::from_parts(parts, ()), captured))
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(result) => result,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

/// Streaming variant of [`forward_collect_headermap`].
pub async fn forward_stream_headermap(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: Bytes,
    timeout_ms: Option<u64>,
) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
    let req = build_upstream_request_from_headermap(method, absolute_url, headers, body)?;
    let fut = async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Upstream request failed: {}", e)))?;
        Ok(resp.into_parts())
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(result) => result,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

pub async fn forward_stream_headermap_body(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: UpstreamBody,
    timeout_ms: Option<u64>,
) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
    let req = build_upstream_request_from_headermap_body(method, absolute_url, headers, body)?;
    let fut = async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| PostGateError::Proxy(format!("Upstream request failed: {}", e)))?;
        Ok(resp.into_parts())
    };

    match timeout_ms {
        Some(ms) => match tokio::time::timeout(std::time::Duration::from_millis(ms), fut).await {
            Ok(result) => result,
            Err(_) => Err(PostGateError::Proxy(format!(
                "Upstream request timed out after {} ms",
                ms
            ))),
        },
        None => fut.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::CertificateAuthority;
    use crate::proxy::tls::{crypto_provider, TlsAcceptor};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn upstream_http2_client_handshake_and_ca_cache_isolation_succeed() {
        let ca1 = CertificateAuthority::new().unwrap();
        let ca2 = CertificateAuthority::new().unwrap();

        // Bracketed IPv6 host certificate generation + AKI extension check
        let ipv6_cert = ca1.get_cert_for_host("[::1]").unwrap();
        let (_, parsed_ipv6) =
            x509_parser::parse_x509_certificate(ipv6_cert.cert_chain[0].as_ref()).unwrap();
        assert!(
            parsed_ipv6
                .extensions()
                .iter()
                .any(|ext| ext.oid == x509_parser::oid_registry::OID_X509_EXT_AUTHORITY_KEY_IDENTIFIER),
            "Leaf certificate must carry Authority Key Identifier extension"
        );

        // Spawn a real TLS + ALPN h2 server signed by `ca1`, while ALSO
        // populating `ca2` for "localhost" to verify per-CA ServerConfig isolation.
        let _acceptor_ca2 = TlsAcceptor::new(&ca2, "localhost", true).unwrap();
        let acceptor_ca1 = TlsAcceptor::new(&ca1, "localhost", true).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let tls = acceptor_ca1.accept(tcp).await.unwrap();
            let mut h2_conn = h2::server::handshake(tls).await.unwrap();
            if let Some(Ok((_req, mut respond))) = h2_conn.accept().await {
                let resp = Response::builder().status(200).body(()).unwrap();
                let mut send = respond.send_response(resp, false).unwrap();
                send.send_data(Bytes::from_static(b"h2-ok"), true).unwrap();
            }
            let _ = h2_conn.accept().await;
        });

        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(rustls::pki_types::CertificateDer::from(
                ca1.get_ca_der().to_vec(),
            ))
            .unwrap();
        let tls_cfg = rustls::ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();

        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_nodelay(true);
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls_cfg)
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(http);

        // Exercises the exact `configure_upstream_client_builder` H2 timer +
        // window configuration used in production `build_upstream_client`.
        let client: SharedClient = Arc::new(
            configure_upstream_client_builder(8, Duration::from_secs(30)).build(https),
        );

        let url = format!("https://localhost:{}/ping", addr.port());
        let (resp, body) = forward_collect(
            &client,
            hyper::Method::GET,
            &url,
            &HashMap::new(),
            Bytes::new(),
            Some(5_000),
        )
        .await
        .unwrap();

        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(resp.version(), hyper::Version::HTTP_2);
        assert_eq!(body.data, Bytes::from_static(b"h2-ok"));

        drop(client);
        server.await.unwrap();
    }
}
