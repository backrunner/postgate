//! Shared upstream HTTP/HTTPS client with:
//! * Single-flight TTL DNS caching ([`CachingDnsResolver`])
//! * Fast Happy Eyeballs (35ms stagger instead of hyper's 300ms default)
//! * Cold-origin HTTPS/H2 handshake coalescing ([`OriginCoalescer`]) so a burst
//!   of 20–50 parallel H2 streams to a cold domain establishes ONE upstream
//!   TCP+TLS+H2 connection instead of racing 20–50 discarded handshakes
//! * Tuned HTTP/2 framing (`max_frame_size = 64 KiB`, adaptive flow-control
//!   window, 1 MiB stream / 4 MiB connection initial windows)
//! * Optional task-local microsecond upstream connect+TLS timing instrumentation

use crate::error::{PostGateError, Result};
use crate::proxy::body::{collect_body, CapturedBody, MAX_BODY_SIZE};
use crate::proxy::dns::CachingDnsResolver;
use bytes::Bytes;
use dashmap::DashMap;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::header::HeaderMap;
use hyper::{Request, Response, Uri};
use hyper_rustls::{HttpsConnector, MaybeHttpsStream};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use moka::sync::Cache;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tower_service::Service;

/// Boxed error type for upstream request bodies so HTTP/1 (`hyper::Error`),
/// HTTP/2 (`h2::Error`), and buffered (`Infallible`) bodies all share one
/// pooled `Client`.
pub type UpstreamBoxError = Box<dyn std::error::Error + Send + Sync>;

/// Boxed body type matching what the proxy forwards. Using a single body type
/// across the proxy lets us store exactly one client.
pub type UpstreamBody = BoxBody<Bytes, UpstreamBoxError>;

/// Per-request upstream connection timing captured by [`SmartUpstreamConnector`]
/// when [`UPSTREAM_TIMING`] is scoped around an upstream dispatch.
#[derive(Debug, Default)]
pub struct UpstreamTimingSample {
    /// Total DNS + TCP + upstream TLS time in microseconds (`0` when a pooled
    /// connection was reused).
    pub connect_tls_us: AtomicU64,
    /// `true` if `SmartUpstreamConnector::call` was NOT invoked (pooled reuse).
    pub reused_connection: AtomicBool,
}

impl UpstreamTimingSample {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            connect_tls_us: AtomicU64::new(0),
            reused_connection: AtomicBool::new(true),
        })
    }
}

tokio::task_local! {
    pub static UPSTREAM_TIMING: Arc<UpstreamTimingSample>;
}

/// Coalesces cold HTTPS origin handshakes so concurrent browser H2 streams to
/// an uncached host wait for the single leader TCP+TLS+ALPN handshake instead
/// of opening N duplicate connections under `hyper-util`'s `Ver::Auto`.
#[derive(Clone)]
pub struct OriginCoalescer {
    warmed: Cache<String, bool>,
    in_flight: Arc<DashMap<String, Arc<Notify>>>,
}

impl OriginCoalescer {
    pub fn new(idle_timeout: Duration) -> Self {
        Self {
            warmed: Cache::builder()
                .max_capacity(4096)
                .time_to_live(idle_timeout)
                .build(),
            in_flight: Arc::new(DashMap::new()),
        }
    }

    #[inline]
    fn origin_key_from_uri(uri: &Uri) -> Option<String> {
        if uri.scheme_str() != Some("https") {
            return None;
        }
        let host = uri.host()?;
        let port = uri.port_u16().unwrap_or(443);
        Some(format!("{}:{}", host.to_ascii_lowercase(), port))
    }

    pub fn mark_warmed(&self, origin: &str) {
        self.warmed.insert(origin.to_string(), true);
        if let Some((_, notify)) = self.in_flight.remove(origin) {
            notify.notify_waiters();
        }
    }

    pub fn wake_in_flight(&self, origin: &str) {
        if let Some((_, notify)) = self.in_flight.remove(origin) {
            notify.notify_waiters();
        }
    }

    /// Coordinate cold HTTPS origin entry before calling `client.request(req)`.
    ///
    /// Returns an optional RAII guard for the leader (ensuring waiters are
    /// always woken if the leader is cancelled before connecting). Followers
    /// wait up to 300ms for the leader's TLS handshake to complete and then
    /// yield once so `hyper-util` inserts the H2 handle into its pool.
    async fn enter_origin(&self, uri: &Uri) -> Option<LeaderGuard> {
        let origin = Self::origin_key_from_uri(uri)?;
        if self.warmed.contains_key(&origin) {
            return None;
        }

        let (notify, is_leader) = {
            use dashmap::mapref::entry::Entry;
            match self.in_flight.entry(origin.clone()) {
                Entry::Occupied(existing) => (Arc::clone(existing.get()), false),
                Entry::Vacant(vacant) => {
                    let n = Arc::new(Notify::new());
                    vacant.insert(Arc::clone(&n));
                    (n, true)
                }
            }
        };

        if is_leader {
            return Some(LeaderGuard {
                coalescer: self.clone(),
                origin,
            });
        }

        // Follower: register listener, double-check cache, then wait briefly
        // for the leader's TCP+TLS handshake to finish.
        let notified = notify.notified();
        if self.warmed.contains_key(&origin) {
            return None;
        }
        let _ = tokio::time::timeout(Duration::from_millis(300), notified).await;
        // Give hyper-util one scheduling turn to install the H2 SendRequest in
        // the connection pool right after SmartUpstreamConnector returns.
        tokio::task::yield_now().await;
        None
    }
}

struct LeaderGuard {
    coalescer: OriginCoalescer,
    origin: String,
}

impl Drop for LeaderGuard {
    fn drop(&mut self) {
        self.coalescer.wake_in_flight(&self.origin);
    }
}

/// Connector wrapper around `HttpsConnector<HttpConnector<CachingDnsResolver>>`
/// that records upstream connect+TLS timings and notifies [`OriginCoalescer`]
/// as soon as the TCP+TLS handshake finishes (before waiting for HTTP TTFB).
#[derive(Clone)]
pub struct SmartUpstreamConnector {
    inner: HttpsConnector<HttpConnector<CachingDnsResolver>>,
    coalescer: OriginCoalescer,
}

impl Service<Uri> for SmartUpstreamConnector {
    type Response = MaybeHttpsStream<TokioIo<TcpStream>>;
    type Error = UpstreamBoxError;
    type Future = Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let origin = OriginCoalescer::origin_key_from_uri(&dst);
        let coalescer = self.coalescer.clone();
        let timing = UPSTREAM_TIMING.try_with(Arc::clone).ok();
        let fut = self.inner.call(dst);
        Box::pin(async move {
            let t0 = Instant::now();
            match fut.await {
                Ok(stream) => {
                    if let Some(sample) = timing {
                        sample
                            .connect_tls_us
                            .store(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
                        sample.reused_connection.store(false, Ordering::Relaxed);
                    }
                    if let Some(ref origin) = origin {
                        coalescer.mark_warmed(origin);
                    }
                    Ok(stream)
                }
                Err(err) => {
                    if let Some(ref origin) = origin {
                        coalescer.wake_in_flight(origin);
                    }
                    Err(err)
                }
            }
        })
    }
}

/// Handle to a shared hyper client paired with its cold-origin coalescer.
#[derive(Clone)]
pub struct SharedClient {
    inner: Arc<Client<SmartUpstreamConnector, UpstreamBody>>,
    coalescer: OriginCoalescer,
    dns_resolver: CachingDnsResolver,
}

impl SharedClient {
    /// Dispatch a request through the pooled upstream client with cold-origin
    /// H2 coalescing.
    pub async fn request(
        &self,
        req: Request<UpstreamBody>,
    ) -> std::result::Result<Response<hyper::body::Incoming>, hyper_util::client::legacy::Error>
    {
        let _leader = self.coalescer.enter_origin(req.uri()).await;
        self.inner.request(req).await
    }

    /// Access the shared DNS cache resolver (used for `CONNECT` prefetch,
    /// passthrough tunneling, WebSocket, and chained proxies).
    pub fn dns_resolver(&self) -> &CachingDnsResolver {
        &self.dns_resolver
    }
}

/// Build the shared upstream client with DNS caching, fast Happy Eyeballs,
/// cold-origin H2 coalescing, and tuned HTTP/2 framing.
pub fn build_upstream_client(
    enable_http2: bool,
    max_idle_per_host: usize,
    idle_timeout: Duration,
) -> SharedClient {
    build_upstream_client_with_dns(
        enable_http2,
        max_idle_per_host,
        idle_timeout,
        CachingDnsResolver::new(),
    )
}

pub fn build_upstream_client_with_dns(
    enable_http2: bool,
    max_idle_per_host: usize,
    idle_timeout: Duration,
    dns_resolver: CachingDnsResolver,
) -> SharedClient {
    let mut http = HttpConnector::new_with_resolver(dns_resolver.clone());
    http.enforce_http(false);
    http.set_nodelay(true);
    http.set_keepalive(Some(Duration::from_secs(60)));
    http.set_connect_timeout(Some(Duration::from_secs(30)));
    http.set_happy_eyeballs_timeout(Some(Duration::from_millis(35)));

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

    let coalescer = OriginCoalescer::new(idle_timeout);
    let smart = SmartUpstreamConnector {
        inner: https,
        coalescer: coalescer.clone(),
    };

    SharedClient {
        inner: Arc::new(
            configure_upstream_client_builder(max_idle_per_host, idle_timeout).build(smart),
        ),
        coalescer,
        dns_resolver,
    }
}

fn configure_upstream_client_builder(
    max_idle_per_host: usize,
    idle_timeout: Duration,
) -> hyper_util::client::legacy::Builder {
    // Connection pool + HTTP/2 tuning:
    // - `timer` is required by hyper's HTTP/2 client ping channel; `pool_timer`
    //   is required by hyper-util for `pool_idle_timeout` to reap idle sockets.
    // - Explicit 1 MiB stream / 4 MiB connection H2 windows + adaptive BDP
    //   window + 64 KiB max frame size maximize throughput from the first RTT.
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
        .http2_adaptive_window(true)
        .http2_max_frame_size(64 * 1024)
        .http2_keep_alive_interval(Some(Duration::from_secs(30)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(false);
    client_builder
}

/// Forward a request to an absolute URL through the shared client, then
/// collect the response body eagerly.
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
    if let Some(proxy) = upstream_proxy {
        return super::chain::forward_via_proxy(
            client.dns_resolver(),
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

/// Forward a request through a chained upstream proxy and return a streaming
/// response `(Parts, Incoming)` so TTFB matches the upstream proxy.
pub async fn forward_stream_via_proxy(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: &HeaderMap,
    body: UpstreamBody,
    proxy: &crate::rules::UpstreamProxy,
    timeout_ms: Option<u64>,
) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
    super::chain::forward_via_proxy_stream(
        client.dns_resolver(),
        method,
        absolute_url,
        headers,
        body,
        proxy,
        timeout_ms,
    )
    .await
}

/// Forward a request to an absolute URL and return the streaming response
/// (parts + unconsumed body) so the caller can either collect or pass through.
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
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn upstream_http2_client_handshake_and_ca_cache_isolation_succeed() {
        let ca1 = CertificateAuthority::new().unwrap();
        let ca2 = CertificateAuthority::new().unwrap();

        // Bracketed IPv6 host certificate generation + AKI extension check
        let ipv6_cert = ca1.get_cert_for_host("[::1]").unwrap();
        assert_eq!(ipv6_cert.cert_chain.len(), 1, "Leaf-only chain omits root CA");
        let (_, parsed_ipv6) =
            x509_parser::parse_x509_certificate(ipv6_cert.cert_chain[0].as_ref()).unwrap();
        assert!(
            parsed_ipv6
                .extensions()
                .iter()
                .any(|ext| ext.oid == x509_parser::oid_registry::OID_X509_EXT_AUTHORITY_KEY_IDENTIFIER),
            "Leaf certificate must carry Authority Key Identifier extension"
        );

        let _acceptor_ca2 = TlsAcceptor::new(&ca2, "localhost", true).unwrap();
        let ca1_for_server = ca1.clone();
        let acceptor_ca1 = TlsAcceptor::new(&ca1, "localhost", true).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tcp_accepts = Arc::new(AtomicUsize::new(0));
        let tcp_accepts_srv = Arc::clone(&tcp_accepts);

        let server = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tcp_accepts_srv.fetch_add(1, Ordering::Relaxed);
                let acceptor = TlsAcceptor::new(&ca1_for_server, "localhost", true).unwrap();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let Ok(mut h2_conn) = h2::server::handshake(tls).await else {
                        return;
                    };
                    while let Some(Ok((_req, mut respond))) = h2_conn.accept().await {
                        let resp = Response::builder().status(200).body(()).unwrap();
                        if let Ok(mut send) = respond.send_response(resp, false) {
                            let _ = send.send_data(Bytes::from_static(b"h2-ok"), true);
                        }
                    }
                });
            }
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

        let dns = CachingDnsResolver::new();
        let mut http = HttpConnector::new_with_resolver(dns.clone());
        http.enforce_http(false);
        http.set_nodelay(true);
        http.set_happy_eyeballs_timeout(Some(Duration::from_millis(35)));
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls_cfg)
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(http);

        let coalescer = OriginCoalescer::new(Duration::from_secs(30));
        let smart = SmartUpstreamConnector {
            inner: https,
            coalescer: coalescer.clone(),
        };
        let client = SharedClient {
            inner: Arc::new(
                configure_upstream_client_builder(8, Duration::from_secs(30)).build(smart),
            ),
            coalescer,
            dns_resolver: dns,
        };

        // Fire 16 concurrent cold H2 requests and confirm coalescing keeps
        // TCP+TLS connections dramatically below 16 (ideally 1).
        let url = format!("https://localhost:{}/ping", addr.port());
        let mut handles = Vec::new();
        for _ in 0..16 {
            let client = client.clone();
            let url = url.clone();
            handles.push(tokio::spawn(async move {
                let timing = UpstreamTimingSample::new();
                UPSTREAM_TIMING
                    .scope(Arc::clone(&timing), async move {
                        forward_collect(
                            &client,
                            hyper::Method::GET,
                            &url,
                            &HashMap::new(),
                            Bytes::new(),
                            Some(5_000),
                        )
                        .await
                    })
                    .await
                    .unwrap()
            }));
        }

        for h in handles {
            let (resp, body) = h.await.unwrap();
            assert_eq!(resp.status().as_u16(), 200);
            assert_eq!(resp.version(), hyper::Version::HTTP_2);
            assert_eq!(body.data, Bytes::from_static(b"h2-ok"));
        }

        let accepts = tcp_accepts.load(Ordering::Relaxed);
        assert!(
            accepts <= 2,
            "Cold H2 burst of 16 requests should coalesce onto <=2 TCP connections, got {accepts}"
        );

        drop(acceptor_ca1);
        drop(client);
        server.abort();
    }
}
