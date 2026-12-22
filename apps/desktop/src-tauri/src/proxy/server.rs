use crate::cert::CertificateAuthority;
use crate::error::{PostGateError, Result};
use crate::proxy::dns::CachingDnsResolver;
use crate::proxy::handler::{handle_connection, ProxyContext};
use crate::proxy::resource::RemoteResourceCache;
use crate::proxy::upstream::build_upstream_client_with_dns;
use crate::proxy::BodyStorage;
use crate::rules::RuleEngine;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockAddr, Socket, TcpKeepalive, Type};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const LISTEN_BACKLOG: i32 = 1024;

/// Proxy server configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyConfig {
    pub port: u16,
    #[serde(rename = "enableHttp2")]
    pub enable_http2: bool,
    #[serde(rename = "enableQuic")]
    pub enable_quic: bool,
    #[serde(rename = "quicPort")]
    pub quic_port: Option<u16>,
    #[serde(rename = "debugPort", default = "default_debug_port")]
    pub debug_port: u16,
    /// Accept connections from other devices on the network, not only from
    /// this computer.
    #[serde(rename = "allowLan", default)]
    pub allow_lan: bool,
    /// Maximum connections per upstream host
    #[serde(rename = "maxConnectionsPerHost", default = "default_max_connections")]
    pub max_connections_per_host: usize,
    /// Connection idle timeout in seconds
    #[serde(rename = "connectionIdleTimeout", default = "default_idle_timeout")]
    pub connection_idle_timeout: u64,
}

fn default_max_connections() -> usize {
    32
}
fn default_idle_timeout() -> u64 {
    60
}
fn default_debug_port() -> u16 {
    9229
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            port: 8899,
            enable_http2: true,
            enable_quic: false,
            quic_port: None,
            debug_port: default_debug_port(),
            allow_lan: false,
            max_connections_per_host: default_max_connections(),
            connection_idle_timeout: default_idle_timeout(),
        }
    }
}

impl ProxyConfig {
    pub fn validate(&self) -> Result<()> {
        if self.port == 0 {
            return Err(PostGateError::InvalidState(
                "Proxy port must be between 1 and 65535".into(),
            ));
        }
        if self.debug_port == 0 {
            return Err(PostGateError::InvalidState(
                "Debug server port must be between 1 and 65535".into(),
            ));
        }
        if self.quic_port == Some(0) {
            return Err(PostGateError::InvalidState(
                "QUIC port must be between 1 and 65535".into(),
            ));
        }
        Ok(())
    }
}

/// Proxy server status
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ProxyStatus {
    Stopped,
    Starting,
    Running,
    Stopping,
    Error,
}

/// Bind a high-backlog non-blocking TCP listener (`listen(1024)`) with
/// `SO_REUSEADDR` (and `IPV6_V6ONLY` for IPv6 sockets so v4 and v6 can coexist
/// on the same loopback port without conflict).
fn bind_tuned_listener(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let domain = if addr.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    socket.set_reuse_address(true)?;
    if addr.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&SockAddr::from(addr))?;
    socket.listen(LISTEN_BACKLOG)?;
    let std_listener: std::net::TcpListener = socket.into();
    TcpListener::from_std(std_listener)
}

fn configure_client_socket(stream: &TcpStream) {
    // Disable Nagle's algorithm so small HTTP/TLS/H2 frames are never delayed
    // 40-200ms waiting for TCP delayed ACKs.
    let _ = stream.set_nodelay(true);
    let sock_ref = socket2::SockRef::from(stream);
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(60))
        .with_interval(Duration::from_secs(15));
    let _ = sock_ref.set_tcp_keepalive(&keepalive);
}

/// MITM Proxy Server
pub struct ProxyServer {
    config: ProxyConfig,
    ctx: Arc<ProxyContext>,
    running: Arc<AtomicBool>,
    shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    #[cfg(feature = "quic")]
    quic_server: Option<super::quic::QuicServer>,
}

impl ProxyServer {
    /// Create a new proxy server
    pub fn new(
        config: ProxyConfig,
        ca: CertificateAuthority,
        rule_engine: Arc<RuleEngine>,
        body_storage: Arc<BodyStorage>,
        app_state: Arc<AppState>,
    ) -> Self {
        let dns_resolver = CachingDnsResolver::new();
        let upstream_client = build_upstream_client_with_dns(
            config.enable_http2,
            config.max_connections_per_host.max(1),
            Duration::from_secs(config.connection_idle_timeout.max(1)),
            dns_resolver.clone(),
        );

        let ctx = Arc::new(ProxyContext {
            ca: Arc::new(parking_lot::RwLock::new(Arc::new(ca))),
            listen_port: std::sync::atomic::AtomicU16::new(config.port),
            rule_engine,
            body_storage,
            app_state,
            enable_http2: config.enable_http2,
            upstream_client,
            dns_resolver,
            remote_resource_cache: RemoteResourceCache::new(),
            shutdown: CancellationToken::new(),
        });

        Self {
            config,
            ctx,
            running: Arc::new(AtomicBool::new(false)),
            shutdown_tx: None,
            #[cfg(feature = "quic")]
            quic_server: None,
        }
    }

    /// Start the proxy server
    pub async fn start(&mut self) -> Result<()> {
        self.config.validate()?;

        if self.running.load(Ordering::SeqCst) {
            return Err(PostGateError::InvalidState("Proxy already running".into()));
        }

        #[cfg(not(feature = "quic"))]
        if self.config.enable_quic {
            return Err(PostGateError::InvalidState(
                "QUIC is enabled in proxy settings, but this build was compiled without the `quic` feature"
                    .into(),
            ));
        }

        let bind = |addr| {
            bind_tuned_listener(addr)
                .map_err(|e| PostGateError::Proxy(format!("Failed to bind to {}: {}", addr, e)))
        };
        let loopback_v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, self.config.port));
        let (addr_v4, addr_v6) = if self.config.allow_lan {
            // macOS lets us listen on all addresses while another program has
            // the same port on 127.0.0.1, which would then get local requests.
            drop(bind(loopback_v4)?);
            (
                SocketAddr::from((Ipv4Addr::UNSPECIFIED, self.config.port)),
                SocketAddr::from((Ipv6Addr::UNSPECIFIED, self.config.port)),
            )
        } else {
            (
                loopback_v4,
                SocketAddr::from((Ipv6Addr::LOCALHOST, self.config.port)),
            )
        };
        let listener_v4 = bind(addr_v4)?;
        if let Ok(bound) = listener_v4.local_addr() {
            self.ctx.listen_port.store(bound.port(), Ordering::Relaxed);
        }

        // Best-effort IPv6 listener so clients configured with
        // `localhost:<port>` connect immediately via ::1 on macOS instead of
        // paying an IPv6 ECONNREFUSED fallback round-trip.
        let listener_v6 = match bind_tuned_listener(addr_v6) {
            Ok(l) => {
                tracing::info!("Proxy server also listening on {}", addr_v6);
                Some(l)
            }
            Err(e) => {
                tracing::debug!("IPv6 bind {} skipped: {}", addr_v6, e);
                None
            }
        };

        #[cfg(feature = "quic")]
        if self.config.enable_quic {
            // Always on loopback: the bridge hides where a connection came from,
            // so every QUIC client would count as this computer.
            let quic_addr = SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                self.config.quic_port.unwrap_or(self.config.port),
            ));
            self.quic_server = Some(super::quic::QuicServer::start(
                quic_addr,
                loopback_v4,
                Arc::clone(&self.ctx.ca),
                self.config.max_connections_per_host,
                Duration::from_secs(self.config.connection_idle_timeout.max(1)),
            )?);
            if let Some(server) = &self.quic_server {
                tracing::info!("HTTP/3 ingress listening on {}", server.local_addr()?);
            }
        }

        tracing::info!("Proxy server listening on {}", addr_v4);

        self.running.store(true, Ordering::SeqCst);

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        self.shutdown_tx = Some(shutdown_tx);

        // Spawn IPv4 accept loop
        {
            let running = self.running.clone();
            let ctx = self.ctx.clone();
            let mut rx = shutdown_rx.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = Self::accept_loop(listener_v4, ctx, running.clone()) => {
                        tracing::info!("IPv4 accept loop ended");
                    }
                    _ = rx.changed() => {
                        tracing::info!("IPv4 accept loop received shutdown signal");
                    }
                }
                running.store(false, Ordering::SeqCst);
            });
        }

        // Spawn IPv6 accept loop if bound
        if let Some(listener_v6) = listener_v6 {
            let running = self.running.clone();
            let ctx = self.ctx.clone();
            let mut rx = shutdown_rx;
            tokio::spawn(async move {
                tokio::select! {
                    _ = Self::accept_loop(listener_v6, ctx, running) => {
                        tracing::debug!("IPv6 accept loop ended");
                    }
                    _ = rx.changed() => {
                        tracing::debug!("IPv6 accept loop received shutdown signal");
                    }
                }
            });
        }

        Ok(())
    }

    /// Accept loop for incoming connections with transient-error backoff.
    async fn accept_loop(listener: TcpListener, ctx: Arc<ProxyContext>, running: Arc<AtomicBool>) {
        while running.load(Ordering::Relaxed) {
            match listener.accept().await {
                Ok((stream, peer_addr)) => {
                    configure_client_socket(&stream);
                    let ctx = ctx.clone();

                    tokio::spawn(async move {
                        let shutdown = ctx.shutdown.clone();
                        let connection = handle_connection(stream, peer_addr, ctx);
                        if let Some(Err(e)) = shutdown.run_until_cancelled(connection).await {
                            tracing::debug!("Connection error from {}: {}", peer_addr, e);
                        }
                    });
                }
                Err(e) => {
                    if running.load(Ordering::Relaxed) {
                        tracing::error!("Failed to accept connection: {}", e);
                        // Avoid 100% CPU spin on EMFILE / ENFILE descriptor exhaustion.
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }
        }
    }

    /// Stop the proxy server
    pub async fn stop(&mut self) -> Result<()> {
        if !self.running.load(Ordering::SeqCst) {
            return Ok(());
        }

        tracing::info!("Stopping proxy server...");

        self.running.store(false, Ordering::SeqCst);

        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        // Clients keep connections open for a long time and would otherwise go
        // on using the stopped proxy.
        self.ctx.shutdown.cancel();

        #[cfg(feature = "quic")]
        if let Some(server) = self.quic_server.take() {
            server.shutdown().await;
        }

        // Give listeners a brief moment to drop before returning
        tokio::time::sleep(Duration::from_millis(20)).await;

        tracing::info!("Proxy server stopped");
        Ok(())
    }

    /// Check if the proxy is running
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Get the current status
    pub fn status(&self) -> ProxyStatus {
        if self.running.load(Ordering::SeqCst) {
            ProxyStatus::Running
        } else {
            ProxyStatus::Stopped
        }
    }

    /// Get the configuration
    pub fn config(&self) -> &ProxyConfig {
        &self.config
    }

    /// Clear cached DNS entries on the active proxy server.
    pub fn clear_dns_cache(&self) {
        self.ctx.dns_resolver.clear();
    }

    /// Hot-swap the active Certificate Authority for subsequent TLS tunnels
    /// without dropping existing connections (used on CA regeneration / profile import).
    pub fn update_ca(&self, ca: CertificateAuthority) {
        *self.ctx.ca.write() = Arc::new(ca);
    }
}

#[cfg(test)]
mod tests {
    use super::{ProxyConfig, ProxyServer};
    use crate::state::AppState;
    use http_body_util::BodyExt;
    use std::sync::Arc;

    /// Not one of this computer's addresses.
    const OTHER_DEVICE: &str = "203.0.113.5";

    fn test_server(config: ProxyConfig) -> (ProxyServer, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());
        let server = ProxyServer::new(
            config,
            state.get_or_init_ca().unwrap(),
            state.rule_engine.clone(),
            state.body_storage.clone(),
            Arc::clone(&state),
        );
        (server, dir)
    }

    fn own_lan_ip() -> Option<std::net::IpAddr> {
        if_addrs::get_if_addrs()
            .unwrap()
            .into_iter()
            .map(|interface| interface.ip())
            .find(|ip| ip.is_ipv4() && !ip.is_loopback())
    }

    #[test]
    fn other_devices_are_not_allowed_by_default() {
        assert!(!ProxyConfig::default().allow_lan);
        let saved_by_older_version =
            r#"{"port":8899,"enableHttp2":true,"enableQuic":false,"quicPort":null}"#;
        let config: ProxyConfig = serde_json::from_str(saved_by_older_version).unwrap();
        assert!(!config.allow_lan);
    }

    #[tokio::test]
    async fn listens_only_on_loopback_by_default() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let (mut server, _dir) = test_server(ProxyConfig {
            port,
            ..ProxyConfig::default()
        });
        server.start().await.unwrap();

        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok());
        if let Some(ip) = own_lan_ip() {
            assert!(tokio::net::TcpStream::connect((ip, port)).await.is_err());
        }
        server.stop().await.unwrap();
    }

    #[tokio::test]
    async fn refuses_requests_that_lead_back_to_the_proxy() {
        let (server, _dir) = test_server(ProxyConfig::default());
        let mut hosts = vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "127.1.2.3".to_string(),
            "0.0.0.0".to_string(),
            "[::1]".to_string(),
            "[::ffff:127.0.0.1]".to_string(),
        ];
        hosts.extend(own_lan_ip().map(|ip| ip.to_string()));
        for host in hosts {
            for client in ["127.0.0.1", OTHER_DEVICE] {
                let refusal = server
                    .ctx
                    .refuse_target(&format!("http://{host}:8899/x"), client)
                    .await;
                assert_eq!(refusal.map(|r| r.status), Some(508), "{host}");
            }
        }
        for url in ["http://203.0.113.9:8899/", "http://127.0.0.1:3000/"] {
            assert_eq!(server.ctx.refuse_target(url, OTHER_DEVICE).await, None);
        }
    }

    #[tokio::test]
    async fn other_devices_cannot_reach_the_debug_server() {
        let (server, _dir) = test_server(ProxyConfig::default());
        let port = server.ctx.app_state.debug_port_fast();
        for scheme in ["http", "ws"] {
            let url = format!("{scheme}://127.0.0.1:{port}/json/list");
            let refusal = server.ctx.refuse_target(&url, OTHER_DEVICE).await;
            assert_eq!(refusal.map(|r| r.status), Some(403));

            assert_eq!(server.ctx.refuse_target(&url, "127.0.0.1").await, None);
            if let Some(ip) = own_lan_ip() {
                let client = ip.to_string();
                assert_eq!(server.ctx.refuse_target(&url, &client).await, None);
            }
        }
    }

    #[tokio::test]
    async fn own_address_offers_only_the_certificate() {
        let (server, _dir) = test_server(ProxyConfig::default());
        let page = |url: &'static str| server.ctx.own_page("GET", url);

        let setup = page("http://127.0.0.1:8899/").await.unwrap();
        let setup = setup.into_body().collect().await.unwrap().to_bytes();
        let setup = String::from_utf8(setup.to_vec()).unwrap();
        assert!(setup.contains("/postgate-ca.crt") && setup.contains("<code>8899</code>"));

        let certificate = page("http://127.0.0.1:8899/postgate-ca.crt").await.unwrap();
        assert_eq!(
            certificate.headers()["content-type"],
            "application/x-x509-ca-cert"
        );
        let certificate = certificate.into_body().collect().await.unwrap().to_bytes();
        let certificate = String::from_utf8(certificate.to_vec()).unwrap();
        assert!(certificate.contains("BEGIN CERTIFICATE"));
        assert!(!certificate.contains("PRIVATE KEY"));

        // Requests for other servers, or other paths, are not ours to answer.
        assert!(page("http://127.0.0.1:3000/").await.is_none());
        assert!(page("http://203.0.113.9:8899/").await.is_none());
        assert!(page("http://127.0.0.1:8899/ca.key").await.is_none());
    }

    #[test]
    fn validates_listener_ports() {
        assert!(ProxyConfig::default().validate().is_ok());

        let config = ProxyConfig {
            port: 0,
            ..ProxyConfig::default()
        };
        assert!(config.validate().is_err());

        let config = ProxyConfig {
            debug_port: 0,
            ..ProxyConfig::default()
        };
        assert!(config.validate().is_err());

        let config = ProxyConfig {
            quic_port: Some(0),
            ..ProxyConfig::default()
        };
        assert!(config.validate().is_err());
    }
}
