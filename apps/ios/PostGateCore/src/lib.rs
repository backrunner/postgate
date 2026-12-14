use std::collections::HashMap;

pub mod ffi;
pub mod packet;
pub mod proxy;
pub mod rules;
pub mod stream;

#[cfg(feature = "certificate-lab")]
use rcgen::{CertificateParams, DistinguishedName, KeyPair};
#[cfg(feature = "certificate-lab")]
use time::{Duration, OffsetDateTime};

// Re-export types for internal use
#[derive(Debug, Clone)]
pub struct ProxyRequest {
    pub method: String,
    pub url: String,
    pub protocol_version: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RuleAction {
    Host {
        value: String,
    },
    Redirect {
        value: String,
    },
    StatusCode {
        #[serde(rename = "value", alias = "code")]
        code: u16,
    },
    Headers {
        #[serde(rename = "value", alias = "headers")]
        headers: HashMap<String, String>,
    },
    Body {
        #[serde(rename = "value", alias = "content")]
        content: String,
    },
    File {
        #[serde(rename = "value", alias = "path")]
        path: String,
    },
    Delay {
        #[serde(rename = "value", alias = "seconds")]
        seconds: f64,
    },
    Speed {
        #[serde(rename = "value", alias = "kbps")]
        kbps: u32,
    },
    Cors,
    Intercept,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PatternType {
    Exact,
    Wildcard,
    Regex,
    PathPrefix,
    Domain,
    Url,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilterType {
    Method,
    Protocol,
    Port,
    ContentType,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RuleFilter {
    #[serde(rename = "type")]
    pub filter_type: FilterType,
    pub value: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub pattern: String,
    pub pattern_type: PatternType,
    pub action: RuleAction,
    pub filters: Vec<RuleFilter>,
    pub is_enabled: bool,
}

#[derive(Debug)]
pub struct RuleMatch {
    pub rule_id: String,
    pub action: RuleAction,
}

#[derive(Debug)]
pub enum ProxyError {
    InvalidRequest,
    RuleEvaluationFailed,
    CertificateGenerationFailed,
    NetworkError,
}

// High-level Rust API
#[cfg(feature = "certificate-lab")]
pub struct CACertificate {
    pub certificate_pem: String,
    pub private_key_pem: String,
    pub common_name: String,
    pub expires_at: i64,
}

#[cfg(feature = "certificate-lab")]
pub fn generate_certificate(common_name: String) -> Result<CACertificate, ProxyError> {
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, &common_name);
    dn.push(rcgen::DnType::OrganizationName, "PostGate");
    dn.push(rcgen::DnType::CountryName, "US");
    params.distinguished_name = dn;

    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];

    let now = OffsetDateTime::now_utc();
    params.not_before = now;
    params.not_after = now + Duration::days(365);

    let key_pair = KeyPair::generate().map_err(|_| ProxyError::CertificateGenerationFailed)?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|_| ProxyError::CertificateGenerationFailed)?;

    let certificate_pem = cert.pem();
    let private_key_pem = key_pair.serialize_pem();

    let expires_at = (now + Duration::days(365)).unix_timestamp();
    Ok(CACertificate {
        certificate_pem,
        private_key_pem,
        common_name,
        expires_at,
    })
}

pub fn parse_request(data: &[u8]) -> Result<ProxyRequest, ProxyError> {
    proxy::parse_request_impl(data)
}

pub fn match_rule(rules: Vec<Rule>, url: String, method: String) -> Option<RuleMatch> {
    rules::match_rule_impl(&rules, &url, &method)
}
