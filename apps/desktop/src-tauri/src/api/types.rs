use crate::proxy::{ProxyConfig, ProxyStatus};
use crate::rules::Rule;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyStatusView {
    pub status: ProxyStatus,
    pub port: u16,
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<ProxyConfig>,
    pub persistence_enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkAddress {
    pub ip: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuleParseIssue {
    pub line: usize,
    pub message: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuleParseResult {
    pub success: bool,
    pub rules: Vec<Rule>,
    pub errors: Vec<RuleParseIssue>,
    pub warnings: Vec<RuleParseIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuleExplainInput {
    pub url: String,
    #[serde(default = "default_get")]
    pub method: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    pub client_ip: Option<String>,
    pub response_status: Option<u16>,
    #[serde(default)]
    pub response_headers: HashMap<String, String>,
    /// Optional candidate Whistle rules text to test without saving.
    pub candidate_rules: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchedRuleExplain {
    pub raw_line: String,
    pub remaining_path: String,
    pub negated: bool,
    pub priority: i32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleExplainResult {
    pub url: String,
    pub method: String,
    pub matched_count: usize,
    pub matched_rules: Vec<MatchedRuleExplain>,
    pub target_host: Option<String>,
    pub modified_path: Option<String>,
    pub short_circuit_status: Option<u16>,
    pub passthrough_tls: bool,
    pub abort: bool,
    pub capture_enabled: bool,
    pub delay_ms: Option<u64>,
    pub response_delay_ms: Option<u64>,
    pub response_status_override: Option<u16>,
    pub inject_debug: bool,
    pub requires_request_body: bool,
    pub requires_response_body: bool,
    pub plugin: Option<String>,
    pub request_headers_added_or_changed: HashMap<String, String>,
    pub request_headers_removed: Vec<String>,
    pub response_headers_added_or_changed: HashMap<String, String>,
    pub response_headers_removed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSearchInput {
    pub search: Option<String>,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub protocols: Vec<String>,
    #[serde(default)]
    pub status_codes: Vec<u16>,
    #[serde(default)]
    pub content_types: Vec<String>,
    pub has_rules: Option<bool>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
    #[serde(default = "default_true")]
    pub redact: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSearchResult {
    pub items: Vec<crate::state::CapturedRequestData>,
    pub total: usize,
    pub cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureWaitInput {
    pub search: Option<String>,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub protocols: Vec<String>,
    #[serde(default)]
    pub status_codes: Vec<u16>,
    #[serde(default)]
    pub content_types: Vec<String>,
    pub has_rules: Option<bool>,
    /// Also check already-captured requests with `timestamp >= since` so
    /// firing a request right before calling `wait` never races.
    pub since: Option<i64>,
    /// Wait for `Completed`/`Error` event (default true) instead of `Started`.
    #[serde(default = "default_true")]
    pub completed_only: bool,
    /// Timeout in milliseconds (default 15000, max 120000).
    pub timeout_ms: Option<u64>,
    #[serde(default = "default_true")]
    pub redact: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureWaitResult {
    pub matched: bool,
    pub timed_out: bool,
    pub item: Option<crate::state::CapturedRequestData>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderDiffEntry {
    pub name: String,
    pub left: Option<String>,
    pub right: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDiffResult {
    pub left_id: String,
    pub right_id: String,
    pub method_changed: bool,
    pub url_changed: bool,
    pub status_left: Option<u16>,
    pub status_right: Option<u16>,
    pub duration_left_ms: Option<u64>,
    pub duration_right_ms: Option<u64>,
    pub request_size_left: u64,
    pub request_size_right: u64,
    pub response_size_left: Option<u64>,
    pub response_size_right: Option<u64>,
    pub request_header_diffs: Vec<HeaderDiffEntry>,
    pub response_header_diffs: Vec<HeaderDiffEntry>,
    pub request_body_equal: Option<bool>,
    pub response_body_equal: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureBodySide {
    Request,
    Response,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureBodySource {
    Auto,
    Memory,
    Persisted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureBodyEncoding {
    Auto,
    Utf8,
    Base64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureBodyInput {
    pub id: String,
    pub side: CaptureBodySide,
    #[serde(default = "default_body_source")]
    pub source: CaptureBodySource,
    #[serde(default = "default_body_encoding")]
    pub encoding: CaptureBodyEncoding,
    pub max_bytes: Option<usize>,
    #[serde(default = "default_true")]
    pub redact: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureBodyResult {
    pub id: String,
    pub side: String,
    pub source: String,
    pub content_type: Option<String>,
    pub size: usize,
    pub captured_bytes: usize,
    pub truncated: bool,
    pub encoding: String,
    /// Whether `Content-Encoding` was removed, i.e. `content` is not the wire bytes.
    pub decoded: bool,
    pub content: String,
    pub sha256: String,
    pub redacted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CertificateDetail {
    pub installed: bool,
    pub pem: String,
    pub cert_path: String,
    pub key_path: String,
    pub cache_entries: u64,
    pub cache_capacity: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCapabilitiesView {
    pub version: String,
    pub quic: bool,
    pub cloudkit_sync: bool,
    pub icloud_sync: bool,
    pub data_dir: String,
    pub plugins_dir: String,
    pub ca_cert_path: String,
    pub headless: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearCaptureEvent {
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_timestamp: Option<i64>,
}

fn default_true() -> bool {
    true
}

fn default_get() -> String {
    "GET".to_string()
}

fn default_body_source() -> CaptureBodySource {
    CaptureBodySource::Auto
}

fn default_body_encoding() -> CaptureBodyEncoding {
    CaptureBodyEncoding::Auto
}
