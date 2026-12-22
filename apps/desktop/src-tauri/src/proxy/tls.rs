use crate::cert::CertificateAuthority;
use crate::error::{PostGateError, Result};
use crate::proxy::dns::is_loopback_host;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{Resumption, WebPkiServerVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ServerSessionMemoryCache;
use rustls::{DigitallySignedStruct, ServerConfig, SignatureScheme};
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

/// Shared root certificate store for all upstream TLS connections, built once:
/// the bundled Mozilla roots plus everything the operating system trusts
/// (company CAs, `mkcert`, …).
pub fn shared_root_store() -> Arc<rustls::RootCertStore> {
    static ROOTS: OnceLock<Arc<rustls::RootCertStore>> = OnceLock::new();
    Arc::clone(ROOTS.get_or_init(|| {
        let mut root_store = rustls::RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let native = rustls_native_certs::load_native_certs();
        for error in &native.errors {
            tracing::warn!("Could not read some system root certificates: {error}");
        }
        root_store.add_parsable_certificates(native.certs);
        Arc::new(root_store)
    }))
}

/// Build an upstream `rustls::ClientConfig` backed by `aws-lc-rs`, the shared
/// root store, and an enlarged 2048-entry TLS session resumption cache.
///
/// Servers on this machine may use self-signed certificates, because that is
/// how local dev servers are run. `target_is_loopback` says that a `host://`
/// rule sends connections here even though the server name doesn't show it.
pub fn build_upstream_tls_config(
    alpn: &[&[u8]],
    target_is_loopback: bool,
) -> Result<rustls::ClientConfig> {
    let verifier = WebPkiServerVerifier::builder_with_provider(shared_root_store(), crypto_provider())
        .build()
        .map_err(|e| PostGateError::Certificate(format!("TLS verifier error: {}", e)))?;
    let mut config = rustls::ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| PostGateError::Certificate(format!("TLS protocol error: {}", e)))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(UpstreamCertVerifier {
            inner: verifier,
            target_is_loopback,
        }))
        .with_no_client_auth();

    config.resumption = Resumption::in_memory_sessions(CLIENT_SESSION_CACHE_CAPACITY);
    if !alpn.is_empty() {
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    }

    Ok(config)
}

/// Regular certificate verification, except that servers on this machine are
/// accepted with any certificate.
#[derive(Debug)]
struct UpstreamCertVerifier {
    inner: Arc<WebPkiServerVerifier>,
    target_is_loopback: bool,
}

impl ServerCertVerifier for UpstreamCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Err(error)
                if self.target_is_loopback || is_loopback_host(&server_name.to_str()) =>
            {
                tracing::debug!(
                    "Accepting certificate of local server {}: {error}",
                    server_name.to_str()
                );
                Ok(ServerCertVerified::assertion())
            }
            result => result,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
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

/// Cached TLS connector for upstream servers (HTTP/1.1, no ALPN).
pub fn create_tls_connector() -> Result<tokio_rustls::TlsConnector> {
    static CONNECTOR: OnceLock<tokio_rustls::TlsConnector> = OnceLock::new();
    cached_connector(&CONNECTOR, &[], false)
}

/// Cached TLS connector advertising `http/1.1`, used where the connection is
/// opened by hand (WebSockets and chained proxies).
pub fn create_h1_tls_connector(target_is_loopback: bool) -> Result<tokio_rustls::TlsConnector> {
    static CONNECTOR: OnceLock<tokio_rustls::TlsConnector> = OnceLock::new();
    static LOOPBACK_CONNECTOR: OnceLock<tokio_rustls::TlsConnector> = OnceLock::new();
    let cell = if target_is_loopback {
        &LOOPBACK_CONNECTOR
    } else {
        &CONNECTOR
    };
    cached_connector(cell, &[b"http/1.1"], target_is_loopback)
}

fn cached_connector(
    cell: &OnceLock<tokio_rustls::TlsConnector>,
    alpn: &[&[u8]],
    target_is_loopback: bool,
) -> Result<tokio_rustls::TlsConnector> {
    if let Some(existing) = cell.get() {
        return Ok(existing.clone());
    }
    let config = build_upstream_tls_config(alpn, target_is_loopback)?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    Ok(cell.get_or_init(|| connector).clone())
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
