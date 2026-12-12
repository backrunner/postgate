use crate::cert::CertificateAuthority;
use crate::error::{PostGateError, Result};
use rustls::client::Resumption;
use rustls::pki_types::ServerName;
use rustls::server::ServerSessionMemoryCache;
use rustls::ServerConfig;
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsAcceptor as TokioTlsAcceptor;

const IP_SERVER_SESSION_CACHE_CAPACITY: usize = 64;
const CLIENT_SESSION_CACHE_CAPACITY: usize = 2048;

pub fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    static PROVIDER: OnceLock<Arc<rustls::crypto::CryptoProvider>> = OnceLock::new();
    Arc::clone(
        PROVIDER.get_or_init(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider())),
    )
}

/// Shared root certificate store for all upstream TLS connections.
/// Built once from `webpki_roots::TLS_SERVER_ROOTS` instead of cloning ~140
/// root certificates on every upstream handshake.
pub fn shared_root_store() -> Arc<rustls::RootCertStore> {
    static ROOTS: OnceLock<Arc<rustls::RootCertStore>> = OnceLock::new();
    Arc::clone(ROOTS.get_or_init(|| {
        let mut root_store = rustls::RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Arc::new(root_store)
    }))
}

/// Build an upstream `rustls::ClientConfig` backed by `aws-lc-rs`, the shared
/// WebPKI root store, and an enlarged 2048-entry TLS session resumption cache.
pub fn build_upstream_tls_config(alpn: &[&[u8]]) -> Result<rustls::ClientConfig> {
    let mut config = rustls::ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| PostGateError::Certificate(format!("TLS protocol error: {}", e)))?
        .with_root_certificates(shared_root_store())
        .with_no_client_auth();

    config.resumption = Resumption::in_memory_sessions(CLIENT_SESSION_CACHE_CAPACITY);
    if !alpn.is_empty() {
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    }

    Ok(config)
}

/// TLS acceptor for MITM connections
pub struct TlsAcceptor {
    inner: TokioTlsAcceptor,
}

impl TlsAcceptor {
    /// Create a new TLS acceptor for a specific host, scoped to `ca`'s
    /// internal `ServerConfig` cache so CA rotation automatically invalidates
    /// all cached configs and session secrets.
    ///
    /// When `enable_http2` is true the server will offer both `h2` and
    /// `http/1.1` via ALPN; otherwise only `http/1.1`.
    pub fn new(ca: &CertificateAuthority, host: &str, enable_http2: bool) -> Result<Self> {
        let tls_state = ca.tls_state();
        let cache = if enable_http2 {
            &tls_state.h2_configs
        } else {
            &tls_state.h1_configs
        };
        // Fast zero-allocation cache hit
        if let Some(existing) = cache.get(host) {
            return Ok(Self {
                inner: TokioTlsAcceptor::from(existing),
            });
        }

        // Single-flight build on cache miss so parallel CONNECTs to the same
        // cold host don't duplicate certificate signing or ServerConfig setup.
        let config = cache
            .try_get_with(host.to_string(), || -> Result<Arc<ServerConfig>> {
                let certified_key = ca.get_cert_for_host(host)?;
                let key = certified_key.key.clone_key();

                let mut config = ServerConfig::builder_with_provider(crypto_provider())
                    .with_safe_default_protocol_versions()
                    .map_err(|e| PostGateError::Certificate(format!("TLS protocol error: {}", e)))?
                    .with_no_client_auth()
                    .with_single_cert(certified_key.cert_chain.clone(), key)
                    .map_err(|e| PostGateError::Certificate(format!("TLS config error: {}", e)))?;

                // RFC 6066 forbids IP addresses in TLS SNI (`sni == None`), so
                // `rustls` cannot distinguish two IP targets during resumption
                // if they share session_storage/ticketer. Only share resumption
                // storage across DNS hostnames (where rustls enforces SNI match),
                // and keep IP targets isolated per IP.
                let bare_host = host
                    .strip_prefix('[')
                    .and_then(|h| h.strip_suffix(']'))
                    .unwrap_or(host);
                if bare_host.parse::<std::net::IpAddr>().is_err() {
                    config.session_storage = Arc::clone(&tls_state.dns_session_storage);
                    if let Some(ref ticketer) = tls_state.dns_ticketer {
                        config.ticketer = Arc::clone(ticketer);
                    }
                } else {
                    config.session_storage =
                        ServerSessionMemoryCache::new(IP_SERVER_SESSION_CACHE_CAPACITY);
                }

                config.alpn_protocols = if enable_http2 {
                    vec![b"h2".to_vec(), b"http/1.1".to_vec()]
                } else {
                    vec![b"http/1.1".to_vec()]
                };

                Ok(Arc::new(config))
            })
            .map_err(|e| PostGateError::Certificate(e.to_string()))?;

        Ok(Self {
            inner: TokioTlsAcceptor::from(config),
        })
    }

    /// Async-friendly variant that serves cache hits immediately without
    /// spawning and offloads cold certificate signing onto Tokio's blocking
    /// thread pool so async I/O workers never stall on CPU crypto.
    pub async fn get_or_create_async(
        ca: Arc<CertificateAuthority>,
        host: String,
        enable_http2: bool,
    ) -> Result<Self> {
        let cache = if enable_http2 {
            &ca.tls_state().h2_configs
        } else {
            &ca.tls_state().h1_configs
        };
        if let Some(existing) = cache.get(&host) {
            return Ok(Self {
                inner: TokioTlsAcceptor::from(existing),
            });
        }

        tokio::task::spawn_blocking(move || Self::new(&ca, &host, enable_http2))
            .await
            .map_err(|e| PostGateError::Certificate(format!("TLS acceptor task failed: {}", e)))?
    }

    /// Accept a TLS connection from an async stream
    pub async fn accept<S>(
        &self,
        stream: S,
    ) -> Result<tokio_rustls::server::TlsStream<S>>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        self.inner
            .accept(stream)
            .await
            .map_err(|e| PostGateError::Certificate(format!("TLS accept error: {}", e)))
    }
}

/// Create a cached TLS connector for connecting to upstream servers (HTTP/1.1, no ALPN).
pub fn create_tls_connector() -> Result<tokio_rustls::TlsConnector> {
    static CONNECTOR: OnceLock<tokio_rustls::TlsConnector> = OnceLock::new();
    if let Some(existing) = CONNECTOR.get() {
        return Ok(existing.clone());
    }
    let config = build_upstream_tls_config(&[])?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    Ok(CONNECTOR.get_or_init(|| connector).clone())
}

/// Create a TLS connector that advertises the given ALPN protocols to the
/// upstream server. Common ALPN sets (`&[]` and `&[b"http/1.1"]`) are cached
/// globally so TLS session tickets and the WebPKI root store are reused.
pub fn create_tls_connector_with_alpn(alpn: &[&[u8]]) -> Result<tokio_rustls::TlsConnector> {
    if alpn.is_empty() {
        return create_tls_connector();
    }
    if alpn == [b"http/1.1".as_slice()] {
        static H1_CONNECTOR: OnceLock<tokio_rustls::TlsConnector> = OnceLock::new();
        if let Some(existing) = H1_CONNECTOR.get() {
            return Ok(existing.clone());
        }
        let config = build_upstream_tls_config(alpn)?;
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        return Ok(H1_CONNECTOR.get_or_init(|| connector).clone());
    }

    let config = build_upstream_tls_config(alpn)?;
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

/// Parse a host string (including bracketed IPv6 `[::1]`) into a ServerName
pub fn parse_server_name(host: &str) -> Result<ServerName<'static>> {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    ServerName::try_from(bare.to_string())
        .map_err(|_| PostGateError::Certificate(format!("Invalid server name: {}", host)))
}

/// Get TLS protocol version string from rustls ProtocolVersion
pub fn tls_version_string(version: Option<rustls::ProtocolVersion>) -> String {
    match version {
        Some(rustls::ProtocolVersion::TLSv1_0) => "TLS 1.0".to_string(),
        Some(rustls::ProtocolVersion::TLSv1_1) => "TLS 1.1".to_string(),
        Some(rustls::ProtocolVersion::TLSv1_2) => "TLS 1.2".to_string(),
        Some(rustls::ProtocolVersion::TLSv1_3) => "TLS 1.3".to_string(),
        Some(v) => format!("TLS {:?}", v),
        None => "Unknown".to_string(),
    }
}
