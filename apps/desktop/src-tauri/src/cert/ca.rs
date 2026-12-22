use crate::error::{PostGateError, Result};
use moka::sync::Cache;
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PublicKeyData, SanType,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ProducesTickets, ServerSessionMemoryCache, StoresServerSessions};
use rustls::ServerConfig;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration as StdDuration;
use time::{Duration, OffsetDateTime};

/// Maximum number of cached host certificates
const CERT_CACHE_MAX_CAPACITY: u64 = 1000;

/// TTL for cached certificates (23 hours - less than cert validity to ensure fresh certs)
const CERT_CACHE_TTL_HOURS: u64 = 23;

/// Host certificate validity period in days
const HOST_CERT_VALIDITY_DAYS: i64 = 30;

/// Per-CA TLS `ServerConfig` and session-resumption state.
///
/// Bound to a specific [`CertificateAuthority`] instance rather than process
/// globals so CA regeneration / profile import automatically isolates all
/// cached leaf `ServerConfig`s, session caches, and TLS 1.3 ticket keys.
pub(crate) struct CaTlsState {
    pub(crate) h2_configs: Cache<String, Arc<ServerConfig>>,
    pub(crate) h1_configs: Cache<String, Arc<ServerConfig>>,
    pub(crate) dns_session_storage: Arc<dyn StoresServerSessions>,
    pub(crate) dns_ticketer: Option<Arc<dyn ProducesTickets>>,
}

impl CaTlsState {
    fn new() -> Self {
        let build_cache = || {
            Cache::builder()
                .max_capacity(CERT_CACHE_MAX_CAPACITY)
                .time_to_live(StdDuration::from_secs(CERT_CACHE_TTL_HOURS * 3600))
                .build()
        };
        Self {
            h2_configs: build_cache(),
            h1_configs: build_cache(),
            dns_session_storage: ServerSessionMemoryCache::new(4096),
            dns_ticketer: rustls::crypto::aws_lc_rs::Ticketer::new().ok(),
        }
    }

    fn clear(&self) {
        self.h2_configs.invalidate_all();
        self.h1_configs.invalidate_all();
    }
}

/// Certificate Authority for generating TLS certificates
#[derive(Clone)]
pub struct CertificateAuthority {
    /// CA certificate in DER format
    ca_cert_der: Vec<u8>,
    /// CA certificate in PEM format
    ca_cert_pem: String,
    /// CA private key
    ca_key_pair: Arc<KeyPair>,
    /// CA issuer for signing host certificates (rcgen 0.14+)
    ca_issuer: Arc<Issuer<'static, KeyPair>>,
    /// Shared ephemeral leaf keypair reused for dynamically generated host
    /// certificates (standard MITM proxy optimization — avoids generating a
    /// fresh ECDSA keypair on every new hostname while still issuing unique
    /// CA-signed certs per host).
    leaf_key_pair: Arc<KeyPair>,
    /// Pre-serialized PKCS#8 DER bytes of `leaf_key_pair`.
    leaf_key_der: Arc<Vec<u8>>,
    /// Cache of generated host certificates (with TTL and max size)
    cert_cache: Cache<String, Arc<CertifiedKey>>,
    /// Per-CA TLS ServerConfig caches and DNS session resumption state
    tls_state: Arc<CaTlsState>,
}

/// A certified key containing certificate chain and private key
pub struct CertifiedKey {
    pub cert_chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

impl CertificateAuthority {
    /// Create a new Certificate Authority (generates fresh CA)
    pub fn new() -> Result<Self> {
        let (_ca_cert, ca_key_pair, ca_cert_der, ca_cert_pem) = Self::generate_ca()?;

        // Create a second KeyPair for the Issuer (KeyPair doesn't implement Clone in rcgen 0.14)
        let key_pem = ca_key_pair.serialize_pem();
        let issuer_key_pair = KeyPair::from_pem(&key_pem)
            .map_err(|e| PostGateError::Certificate(format!("Failed to re-parse CA key: {}", e)))?;

        // Create issuer from the generated CA for signing host certs
        let cert_der_ref = CertificateDer::from(ca_cert_der.as_slice());
        let ca_issuer = Issuer::from_ca_cert_der(&cert_der_ref, issuer_key_pair).map_err(|e| {
            PostGateError::Certificate(format!("Failed to create CA issuer: {}", e))
        })?;

        let leaf_key_pair = KeyPair::generate().map_err(|e| {
            PostGateError::Certificate(format!("Failed to generate shared leaf key: {}", e))
        })?;
        let leaf_key_der = Arc::new(leaf_key_pair.serialize_der());

        Ok(Self {
            ca_cert_der,
            ca_cert_pem,
            ca_key_pair: Arc::new(ca_key_pair),
            ca_issuer: Arc::new(ca_issuer),
            leaf_key_pair: Arc::new(leaf_key_pair),
            leaf_key_der,
            cert_cache: Self::create_cache(),
            tls_state: Arc::new(CaTlsState::new()),
        })
    }

    /// Create a certificate cache with TTL and max capacity
    fn create_cache() -> Cache<String, Arc<CertifiedKey>> {
        Cache::builder()
            .max_capacity(CERT_CACHE_MAX_CAPACITY)
            .time_to_live(StdDuration::from_secs(CERT_CACHE_TTL_HOURS * 3600))
            .build()
    }

    /// Load CA from files, or create new one if files don't exist
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        let cert_path = data_dir.join("ca.crt");
        let key_path = data_dir.join("ca.key");

        // Try to load existing CA
        if cert_path.exists() && key_path.exists() {
            match Self::load_from_files(&cert_path, &key_path) {
                Ok(ca) => {
                    tracing::info!("Loaded existing CA certificate from {:?}", cert_path);
                    return Ok(ca);
                }
                Err(e) => {
                    tracing::warn!("Failed to load existing CA, generating new one: {}", e);
                }
            }
        }

        // Generate new CA and save it
        let ca = Self::new()?;
        ca.save_to_files(data_dir)?;
        tracing::info!("Generated and saved new CA certificate to {:?}", cert_path);

        Ok(ca)
    }

    /// Load CA from PEM files
    fn load_from_files(cert_path: &Path, key_path: &Path) -> Result<Self> {
        let cert_pem = std::fs::read_to_string(cert_path)?;
        let key_pem = std::fs::read_to_string(key_path)?;

        Self::load_from_pem(&cert_pem, &key_pem)
    }

    /// Load CA from PEM strings.
    pub fn load_from_pem(cert_pem: &str, key_pem: &str) -> Result<Self> {
        // Parse the key pair from PEM
        let key_pair = KeyPair::from_pem(key_pem)
            .map_err(|e| PostGateError::Certificate(format!("Failed to parse CA key: {}", e)))?;

        // Parse certificate PEM to get DER bytes
        let pem_parsed = pem::parse(cert_pem).map_err(|e| {
            PostGateError::Certificate(format!("Failed to parse CA cert PEM: {}", e))
        })?;

        let cert_der_bytes = pem_parsed.contents().to_vec();
        let cert_der_ref = CertificateDer::from(cert_der_bytes.as_slice());

        // Parse using x509-parser to validate and extract info
        let (_, x509_cert) = x509_parser::parse_x509_certificate(&cert_der_bytes).map_err(|e| {
            PostGateError::Certificate(format!("Failed to parse X509 certificate: {}", e))
        })?;

        // Create a second KeyPair for the Issuer (KeyPair doesn't implement Clone in rcgen 0.14)
        let issuer_key_pair = KeyPair::from_pem(key_pem).map_err(|e| {
            PostGateError::Certificate(format!("Failed to re-parse CA key for issuer: {}", e))
        })?;

        // Create Issuer from the existing CA certificate for signing host certs (rcgen 0.14+)
        let ca_issuer = Issuer::from_ca_cert_der(&cert_der_ref, issuer_key_pair).map_err(|e| {
            PostGateError::Certificate(format!("Failed to create CA issuer: {}", e))
        })?;

        // Verify the loaded certificate is a CA
        if !x509_cert.is_ca() {
            return Err(PostGateError::Certificate(
                "Loaded certificate is not a CA".into(),
            ));
        }

        // Verify the private key actually matches the CA certificate's public key
        if key_pair.der_bytes() != x509_cert.public_key().subject_public_key.data.as_ref() {
            return Err(PostGateError::Certificate(
                "CA private key does not match CA certificate public key".into(),
            ));
        }

        let leaf_key_pair = KeyPair::generate().map_err(|e| {
            PostGateError::Certificate(format!("Failed to generate shared leaf key: {}", e))
        })?;
        let leaf_key_der = Arc::new(leaf_key_pair.serialize_der());

        Ok(Self {
            ca_cert_der: cert_der_bytes,
            ca_cert_pem: cert_pem.to_string(),
            ca_key_pair: Arc::new(key_pair),
            ca_issuer: Arc::new(ca_issuer),
            leaf_key_pair: Arc::new(leaf_key_pair),
            leaf_key_der,
            cert_cache: Self::create_cache(),
            tls_state: Arc::new(CaTlsState::new()),
        })
    }

    /// Save CA certificate and key to files
    pub fn save_to_files(&self, data_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(data_dir)?;

        let cert_path = data_dir.join("ca.crt");
        let key_path = data_dir.join("ca.key");

        // Save certificate PEM
        std::fs::write(&cert_path, &self.ca_cert_pem)?;

        // Save private key PEM with 0600 permissions from file creation so the
        // private key is never world-readable on disk even transiently.
        let key_pem = self.ca_key_pair.serialize_pem();
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&key_path)?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            file.write_all(key_pem.as_bytes())?;
            file.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&key_path, key_pem)?;
        }

        tracing::info!("Saved CA certificate and key to {:?}", data_dir);
        Ok(())
    }

    /// Generate a new CA certificate
    fn generate_ca() -> Result<(Certificate, KeyPair, Vec<u8>, String)> {
        let mut params = CertificateParams::default();

        // Set distinguished name
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, "PostGate Root CA");
        dn.push(DnType::OrganizationName, "PostGate");
        dn.push(DnType::CountryName, "US");
        params.distinguished_name = dn;

        // Set validity period (10 years, backdated 5m for client clock skew)
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::minutes(5);
        params.not_after = now + Duration::days(3650);

        // Set as CA
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);

        // Set key usage
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];

        // Generate key pair
        let key_pair = KeyPair::generate().map_err(|e| {
            PostGateError::Certificate(format!("Failed to generate key pair: {}", e))
        })?;

        // Generate certificate
        let cert = params.self_signed(&key_pair).map_err(|e| {
            PostGateError::Certificate(format!("Failed to generate CA cert: {}", e))
        })?;

        let cert_der = cert.der().to_vec();
        let cert_pem = cert.pem();

        Ok((cert, key_pair, cert_der, cert_pem))
    }

    /// Get a certificate for a specific host, generating one if necessary.
    ///
    /// Uses single-flight coalescing (`try_get_with`) so concurrent CONNECT
    /// tunnels to a cold hostname share a single certificate signing pass
    /// instead of racing to sign N duplicate certs.
    pub fn get_cert_for_host(&self, host: &str) -> Result<Arc<CertifiedKey>> {
        // Fast zero-allocation cache hit
        if let Some(cached) = self.cert_cache.get(host) {
            return Ok(cached);
        }

        // Single-flight generation on cache miss
        self.cert_cache
            .try_get_with(host.to_string(), || {
                self.generate_host_cert(host).map(Arc::new)
            })
            .map_err(|e| PostGateError::Certificate(e.to_string()))
    }

    /// Generate a certificate for a specific host
    fn generate_host_cert(&self, host: &str) -> Result<CertifiedKey> {
        let bare_host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);

        let mut params = CertificateParams::default();
        params.use_authority_key_identifier_extension = true;
        // Firefox rejects two certificates of one issuer with the same serial.
        let mut serial = uuid::Uuid::new_v4().into_bytes();
        serial[0] &= 0x7f; // serial numbers are positive
        params.serial_number = Some(serial.to_vec().into());

        // Set distinguished name
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, bare_host);
        dn.push(DnType::OrganizationName, "PostGate Proxy");
        params.distinguished_name = dn;

        // Set validity period (30 days, backdated 5m for LAN/mobile clock skew)
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::minutes(5);
        params.not_after = now + Duration::days(HOST_CERT_VALIDITY_DAYS);

        // Set Subject Alternative Names (IPv4, IPv6, or DNS name; include
        // loopback IPs on `localhost` so IP-targeted loopback handshakes verify).
        let mut sans = Vec::with_capacity(3);
        if let Ok(ip) = bare_host.parse::<std::net::IpAddr>() {
            sans.push(SanType::IpAddress(ip));
        } else {
            sans.push(SanType::DnsName(bare_host.try_into().map_err(|e| {
                PostGateError::Certificate(format!("Invalid DNS name '{}': {}", bare_host, e))
            })?));
            if bare_host.eq_ignore_ascii_case("localhost") {
                sans.push(SanType::IpAddress(std::net::IpAddr::V4(
                    std::net::Ipv4Addr::LOCALHOST,
                )));
                sans.push(SanType::IpAddress(std::net::IpAddr::V6(
                    std::net::Ipv6Addr::LOCALHOST,
                )));
            }
        }
        params.subject_alt_names = sans;

        // Set extended key usage for server auth
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

        // Set key usage: ECDSA P-256 leaf keys MUST assert DigitalSignature
        // without KeyEncipherment (RFC 5480 §3).
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];

        // Sign with CA using the Issuer and shared leaf keypair (rcgen 0.14+)
        let cert = params
            .signed_by(self.leaf_key_pair.as_ref(), &self.ca_issuer)
            .map_err(|e| PostGateError::Certificate(format!("Failed to sign host cert: {}", e)))?;

        // Convert to rustls types. Omit the root CA from the server's TLS
        // Certificate chain per RFC 8446 §4.4.2 (clients already possess the
        // trusted Root CA), saving ~700-900 bytes on every full TLS handshake.
        let cert_der = CertificateDer::from(cert.der().to_vec());
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            self.leaf_key_der.as_ref().clone(),
        ));

        Ok(CertifiedKey {
            cert_chain: vec![cert_der],
            key: key_der,
        })
    }

    /// Get CA certificate in PEM format
    pub fn get_ca_pem(&self) -> &str {
        &self.ca_cert_pem
    }

    /// Get CA private key in PEM format.
    pub fn get_ca_key_pem(&self) -> String {
        self.ca_key_pair.serialize_pem()
    }

    /// Get CA certificate in DER format
    pub fn get_ca_der(&self) -> &[u8] {
        &self.ca_cert_der
    }

    /// Clear the certificate and TLS ServerConfig caches
    pub fn clear_cache(&self) {
        self.cert_cache.invalidate_all();
        self.tls_state.clear();
    }

    pub(crate) fn tls_state(&self) -> &CaTlsState {
        &self.tls_state
    }

    /// Get cache statistics
    pub fn cache_stats(&self) -> (u64, u64) {
        (self.cert_cache.entry_count(), CERT_CACHE_MAX_CAPACITY)
    }
}
