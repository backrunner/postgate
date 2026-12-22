//! Shared upstream HTTP/HTTPS client with:
//! * Single-flight TTL DNS caching ([`CachingDnsResolver`])
//! * Fast Happy Eyeballs (35ms stagger instead of hyper's 300ms default)
//! * Cold-origin HTTPS/H2 handshake coalescing ([`OriginCoalescer`]) so a burst
//!   of 20–50 parallel H2 streams to a cold domain establishes ONE upstream
//!   TCP+TLS+H2 connection instead of racing 20–50 discarded handshakes
//! * Tuned HTTP/2 framing (`max_frame_size = 64 KiB`, adaptive flow-control
//!   window, 1 MiB stream / 4 MiB connection initial windows)
//! * Optional task-local microsecond upstream connect+TLS timing instrumentation

use crate::error::{describe_error, PostGateError, Result};
use crate::proxy::dns::{CachingDnsResolver, HostOverride, DNS_HOST_OVERRIDE};
use bytes::Bytes;
use dashmap::DashMap;
use http_body_util::combinators::BoxBody;
use hyper::header::{HeaderMap, HOST};
use hyper::{Request, Response, Uri};
use hyper_rustls::{HttpsConnector, MaybeHttpsStream};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use moka::sync::Cache;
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

/// A hyper client with its own connection pool and cold-origin coalescer.
struct PooledClient {
    inner: Client<SmartUpstreamConnector, UpstreamBody>,
    coalescer: OriginCoalescer,
}

/// Connections are pooled by scheme and authority only, so requests that must
/// not share a connection with regular traffic to the same authority get a
/// client of their own.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ClientVariant {
    /// `host://` sends this origin to a different server.
    host_override: Option<HostOverride>,
    /// The request carries its own `Host`, which only HTTP/1.1 can transport
    /// independently of the URL.
    http1_only: bool,
}

/// Number of [`ClientVariant`]s whose connection pools are kept.
const MAX_CLIENT_VARIANTS: u64 = 64;

/// Shared upstream clients plus the DNS cache they use.
#[derive(Clone)]
pub struct SharedClient {
    default: Arc<PooledClient>,
    variants: Cache<ClientVariant, Arc<PooledClient>>,
    enable_http2: bool,
    max_idle_per_host: usize,
    idle_timeout: Duration,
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
        let variant = ClientVariant {
            host_override: DNS_HOST_OVERRIDE.try_with(Clone::clone).ok(),
            http1_only: self.enable_http2
                && req.uri().scheme_str() == Some("https")
                && req.headers().contains_key(HOST),
        };
        let client = if variant.host_override.is_none() && !variant.http1_only {
            Arc::clone(&self.default)
        } else {
            self.variants.get_with(variant.clone(), || {
                let dns = match &variant.host_override {
                    Some(host_override) => {
                        self.dns_resolver.with_host_override(host_override.clone())
                    }
                    None => self.dns_resolver.clone(),
                };
                Arc::new(build_pooled_client(
                    self.enable_http2 && !variant.http1_only,
                    self.max_idle_per_host,
                    self.idle_timeout,
                    dns,
                    variant
                        .host_override
                        .as_ref()
                        .is_some_and(HostOverride::is_loopback),
                ))
            })
        };

        let origin = OriginCoalescer::origin_key_from_uri(req.uri());
        let _leader = client.coalescer.enter_origin(req.uri()).await;
        let response = client.inner.request(req).await?;
        if let Some(origin) = origin {
            // Keep the origin warm for as long as its connection is in use.
            client.coalescer.mark_warmed(&origin);
        }
        Ok(response)
    }

    /// Access the shared DNS cache resolver (used for `CONNECT` prefetch,
    /// passthrough tunneling, WebSocket, and chained proxies).
    pub fn dns_resolver(&self) -> &CachingDnsResolver {
        &self.dns_resolver
    }
}

/// Build the shared upstream client with DNS caching, fast Happy Eyeballs,
/// cold-origin H2 coalescing, and tuned HTTP/2 framing.
pub fn build_upstream_client_with_dns(
    enable_http2: bool,
    max_idle_per_host: usize,
    idle_timeout: Duration,
    dns_resolver: CachingDnsResolver,
) -> SharedClient {
    SharedClient {
        default: Arc::new(build_pooled_client(
            enable_http2,
            max_idle_per_host,
            idle_timeout,
            dns_resolver.clone(),
            false,
        )),
        variants: Cache::builder()
            .max_capacity(MAX_CLIENT_VARIANTS)
            .time_to_idle(idle_timeout.max(Duration::from_secs(60)))
            .build(),
        enable_http2,
        max_idle_per_host,
        idle_timeout,
        dns_resolver,
    }
}

fn build_pooled_client(
    enable_http2: bool,
    max_idle_per_host: usize,
    idle_timeout: Duration,
    dns_resolver: CachingDnsResolver,
    target_is_loopback: bool,
) -> PooledClient {
    let mut http = HttpConnector::new_with_resolver(dns_resolver);
    http.enforce_http(false);
    http.set_nodelay(true);
    http.set_keepalive(Some(Duration::from_secs(60)));
    http.set_connect_timeout(Some(Duration::from_secs(30)));
    http.set_happy_eyeballs_timeout(Some(Duration::from_millis(35)));

    let tls_config = super::tls::build_upstream_tls_config(&[], target_is_loopback)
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

    PooledClient {
        inner: configure_upstream_client_builder(max_idle_per_host, idle_timeout).build(smart),
        coalescer,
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

/// Run an upstream call under the `timeout://` limit, if there is one.
pub(super) async fn with_timeout<T>(
    timeout_ms: Option<u64>,
    call: impl Future<Output = Result<T>>,
) -> Result<T> {
    match timeout_ms {
        Some(ms) => tokio::time::timeout(Duration::from_millis(ms), call)
            .await
            .unwrap_or(Err(PostGateError::UpstreamTimeout(ms))),
        None => call.await,
    }
}

/// Forward a request, through an upstream proxy if one is given, and return the
/// response head with its body still streaming so the caller can either collect
/// it or pass it through.
pub async fn forward_stream(
    client: &SharedClient,
    method: hyper::Method,
    absolute_url: &str,
    headers: HeaderMap,
    body: UpstreamBody,
    proxy: Option<&crate::rules::UpstreamProxy>,
    timeout_ms: Option<u64>,
) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
    with_timeout(timeout_ms, async {
        if let Some(proxy) = proxy {
            return super::chain::forward_via_proxy(
                client.dns_resolver(),
                method,
                absolute_url,
                &headers,
                body,
                proxy,
            )
            .await;
        }

        let mut req = Request::builder()
            .method(method)
            .uri(absolute_url)
            .body(body)
            .map_err(|e| {
                PostGateError::Proxy(format!("Failed to build upstream request: {}", e))
            })?;
        *req.headers_mut() = headers;
        let resp = client.request(req).await.map_err(|e| {
            PostGateError::Proxy(format!("Upstream request failed: {}", describe_error(&e)))
        })?;
        Ok(resp.into_parts())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::CertificateAuthority;
    use crate::proxy::body::{collect_body, MAX_BODY_SIZE};
    use crate::proxy::tls::TlsAcceptor;
    use http_body_util::{BodyExt, Empty};
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;

    async fn get(
        client: &SharedClient,
        url: &str,
    ) -> Result<(hyper::http::response::Parts, hyper::body::Incoming)> {
        let body = Empty::<Bytes>::new()
            .map_err(|_: std::convert::Infallible| unreachable!())
            .boxed();
        forward_stream(
            client,
            hyper::Method::GET,
            url,
            HeaderMap::new(),
            body,
            None,
            Some(5_000),
        )
        .await
    }

    /// Plain HTTP server that answers every request with `name` and the
    /// received `Host`, keeping connections open.
    async fn named_server(name: &'static str) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(hyper::server::conn::http1::Builder::new().serve_connection(
                    TokioIo::new(tcp),
                    hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| async move {
                        let host = req.headers()[HOST].to_str().unwrap().to_string();
                        Ok::<_, std::convert::Infallible>(Response::new(
                            http_body_util::Full::new(Bytes::from(format!("{name} {host}"))),
                        ))
                    }),
                ));
            }
        });
        addr
    }

    #[tokio::test]
    async fn host_override_does_not_reuse_connections_of_the_real_server() {
        let real = named_server("real").await;
        let client = build_upstream_client_with_dns(
            true,
            8,
            Duration::from_secs(30),
            CachingDnsResolver::new(),
        );
        let url = format!("http://localhost:{}/", real.port());
        let text = |body| async {
            String::from_utf8(collect_body(body, MAX_BODY_SIZE).await.unwrap().data.to_vec()).unwrap()
        };

        let (_, body) = get(&client, &url).await.unwrap();
        assert_eq!(text(body).await, format!("real localhost:{}", real.port()));

        // Same URL, but nothing listens at the overriding address: reusing the
        // pooled connection would answer the request anyway.
        let host_override = HostOverride {
            host: "localhost".into(),
            target: "::1".into(),
        };
        let result = DNS_HOST_OVERRIDE
            .scope(host_override, get(&client, &url))
            .await;
        assert!(result.is_err());

        assert!(get(&client, &url).await.is_ok());
    }

    #[tokio::test]
    async fn connection_errors_name_their_cause() {
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = unused.local_addr().unwrap().port();
        drop(unused);
        let client = build_upstream_client_with_dns(
            true,
            8,
            Duration::from_secs(30),
            CachingDnsResolver::new(),
        );
        let error = get(&client, &format!("http://127.0.0.1:{port}/"))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.to_lowercase().contains("refused"), "{error}");
    }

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

        // The server is on this machine, so its unknown CA is accepted.
        let client = build_upstream_client_with_dns(
            true,
            8,
            Duration::from_secs(30),
            CachingDnsResolver::new(),
        );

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
                        let (parts, body) = get(&client, &url).await.unwrap();
                        (parts, collect_body(body, MAX_BODY_SIZE).await.unwrap())
                    })
                    .await
            }));
        }

        for h in handles {
            let (resp, body) = h.await.unwrap();
            assert_eq!(resp.status.as_u16(), 200);
            assert_eq!(resp.version, hyper::Version::HTTP_2);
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
