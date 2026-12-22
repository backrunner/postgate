use crate::api::{
    CaptureBodyEncoding, CaptureBodyInput, CaptureBodySide, CaptureBodySource, CaptureSearchInput,
    CaptureWaitInput, RuleExplainInput,
};
use crate::replay::{KeyValuePair, RequestBody, SavedRequest};
use rmcp::schemars;
use serde::Deserialize;
use std::collections::HashMap;

// ==================== Proxy ====================

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StartProxyInput {
    #[schemars(description = "TCP port to listen on (default: 8888).")]
    pub port: Option<u16>,
    #[serde(default = "default_true")]
    #[schemars(description = "Enable HTTP/2 ALPN for TLS MITM connections (default: true).")]
    pub enable_http2: bool,
    #[serde(default)]
    #[schemars(description = "Enable experimental QUIC/HTTP/3 listener (default: false).")]
    pub enable_quic: bool,
    pub quic_port: Option<u16>,
    #[schemars(description = "WebSocket port for the Chobitsu CDP debug server (default: 9229).")]
    pub debug_port: Option<u16>,
    #[serde(default)]
    #[schemars(
        description = "Let other devices on the network use the proxy (default: false). Anyone on the network can then send traffic through this computer, so only enable it when the user asks for it."
    )]
    pub allow_lan: bool,
    pub max_connections_per_host: Option<usize>,
    pub connection_idle_timeout: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetPersistenceInput {
    #[schemars(description = "Whether captured traffic should be persisted to SQLite.")]
    pub enabled: bool,
}

// ==================== Shared ====================

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IdInput {
    #[schemars(description = "Entity unique ID.")]
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PathInput {
    #[schemars(description = "Absolute filesystem path.")]
    pub path: String,
}

// ==================== Rules ====================

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuleGroupLookupInput {
    #[schemars(description = "Rule group ID. Provide either id or name.")]
    pub id: Option<String>,
    #[schemars(description = "Case-insensitive rule group name. Used if id is omitted.")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpsertRuleGroupInput {
    #[schemars(description = "Existing rule group ID to update. If omitted, updates existing group with the same name or creates a new one.")]
    pub id: Option<String>,
    #[schemars(description = "Display name of the rule group.")]
    pub name: String,
    #[schemars(description = "Optional folder path for organizing rule groups.")]
    pub folder: Option<String>,
    #[schemars(description = "Whether the rule group is active. If omitted, an existing group keeps its state and a new one is enabled.")]
    pub enabled: Option<bool>,
    #[schemars(description = "Rule group evaluation priority (lower runs earlier). If omitted, an existing group keeps its priority and a new one gets 0.")]
    pub priority: Option<i32>,
    #[schemars(description = "Whistle-compatible rules text (one rule per line).")]
    pub raw_content: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuleLinesInput {
    #[schemars(description = "Target rule group ID.")]
    pub id: String,
    #[schemars(description = "Rule lines to append or remove.")]
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToggleRuleGroupInput {
    pub id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ValidateRulesInput {
    #[schemars(description = "Whistle-compatible rules text to parse and validate.")]
    pub content: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuleExplainToolInput {
    #[schemars(description = "Full request URL to test against rules, e.g. https://api.example.com/v1/users?active=1")]
    pub url: String,
    #[serde(default = "default_get")]
    #[schemars(description = "HTTP method (default: GET).")]
    pub method: String,
    #[serde(default)]
    #[schemars(description = "Simulated request headers.")]
    pub headers: HashMap<String, String>,
    pub client_ip: Option<String>,
    #[schemars(description = "Simulated upstream HTTP response status (default: 200).")]
    pub response_status: Option<u16>,
    #[serde(default)]
    #[schemars(description = "Simulated upstream response headers (e.g. content-type).")]
    pub response_headers: HashMap<String, String>,
    #[schemars(description = "Optional unsaved Whistle rules text to dry-run instead of active saved rule groups.")]
    pub candidate_rules: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImportWhistleToolInput {
    #[schemars(description = "Path to a Whistle-exported .txt or .json rules file.")]
    pub path: String,
    #[schemars(description = "Optional fallback rule group name for plain-text exports.")]
    pub group_name: Option<String>,
}

// ==================== Values ====================

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ValueNameInput {
    #[schemars(description = "Whistle value key name (referenced as {name} in rules).")]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SaveValueInput {
    pub name: String,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RenameValueInput {
    pub old_name: String,
    pub new_name: String,
}

// ==================== Capture & Streams ====================

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CaptureSearchToolInput {
    #[schemars(description = "Case-insensitive substring matched against URL, host, path, method, content-type, or error.")]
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
    #[schemars(description = "Filter captures with timestamp >= since (epoch ms).")]
    pub since: Option<i64>,
    #[schemars(description = "Filter captures with timestamp <= until (epoch ms).")]
    pub until: Option<i64>,
    pub cursor: Option<String>,
    #[schemars(description = "Max captures returned (1..500, default: 50).")]
    pub limit: Option<usize>,
    #[serde(default = "default_true")]
    #[schemars(description = "Mask sensitive headers like Authorization/Cookie (default: true).")]
    pub redact: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CaptureWaitToolInput {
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
    #[schemars(description = "Also match already-captured traffic since this epoch ms timestamp to prevent races.")]
    pub since: Option<i64>,
    #[serde(default = "default_true")]
    #[schemars(description = "Wait for completed/error responses instead of request start (default: true).")]
    pub completed_only: bool,
    #[schemars(description = "Maximum wait time in milliseconds (100..120000, default: 15000).")]
    pub timeout_ms: Option<u64>,
    #[serde(default = "default_true")]
    pub redact: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CaptureGetInput {
    pub id: String,
    #[serde(default = "default_true")]
    pub redact: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CaptureBodyToolInput {
    pub id: String,
    #[schemars(description = "Body side: 'request' or 'response'.")]
    pub side: String,
    #[schemars(description = "Storage source: 'auto' (default), 'memory', or 'persisted'.")]
    pub source: Option<String>,
    #[schemars(description = "Output encoding: 'auto' (default), 'utf8', or 'base64'.")]
    pub encoding: Option<String>,
    pub max_bytes: Option<usize>,
    #[serde(default = "default_true")]
    pub redact: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDiffInput {
    pub left_id: String,
    pub right_id: String,
    #[serde(default = "default_true")]
    pub redact: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CaptureExportHarInput {
    #[schemars(description = "Optional explicit list of capture IDs to export.")]
    pub ids: Option<Vec<String>>,
    #[schemars(description = "Optional search filter when ids is omitted.")]
    pub search: Option<CaptureSearchToolInput>,
    #[serde(default = "default_true")]
    pub include_bodies: bool,
    #[serde(default = "default_true")]
    pub redact: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClearHistoryBeforeInput {
    #[schemars(description = "Delete persisted capture records older than this epoch ms timestamp.")]
    pub before_timestamp: i64,
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListStreamsInput {
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GetStreamMessagesInput {
    pub connection_id: String,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WaitStreamMessageInput {
    pub connection_id: Option<String>,
    #[schemars(description = "Optional substring to match inside WebSocket/SSE frame data.")]
    pub contains: Option<String>,
    #[schemars(description = "Maximum wait time in milliseconds (100..120000, default: 15000).")]
    pub timeout_ms: Option<u64>,
}

// ==================== Replay ====================

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateCollectionInput {
    pub name: String,
    pub parent_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCollectionInput {
    pub id: String,
    pub name: Option<String>,
    pub parent_id: Option<String>,
    #[serde(default)]
    #[schemars(description = "Set true to move the collection back to root level.")]
    pub move_to_root: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCollectionInput {
    pub id: String,
    #[serde(default)]
    #[schemars(description = "If true, recursively delete child collections and requests; otherwise move them to root.")]
    pub delete_contents: bool,
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListSavedRequestsInput {
    pub collection_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateSavedRequestInput {
    pub name: String,
    pub collection_id: Option<String>,
    #[serde(default = "default_get")]
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub query_params: HashMap<String, String>,
    #[schemars(description = "Optional plain-text/JSON body string.")]
    pub body: Option<String>,
    #[schemars(description = "Optional Content-Type for body (default: application/json if body looks like JSON, else text/plain).")]
    pub content_type: Option<String>,
    #[schemars(description = "Optional full RequestBody JSON object (overrides body/contentType).")]
    pub raw_body: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSavedRequestInput {
    pub id: String,
    pub name: Option<String>,
    pub collection_id: Option<String>,
    #[serde(default)]
    pub move_to_root: bool,
    pub method: Option<String>,
    pub url: Option<String>,
    pub headers: Option<HashMap<String, String>>,
    pub query_params: Option<HashMap<String, String>>,
    pub body: Option<String>,
    pub content_type: Option<String>,
    pub raw_body: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MoveRequestInput {
    pub request_id: String,
    pub collection_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplayExecuteInput {
    #[schemars(description = "Execute an existing saved request by its ID.")]
    pub saved_request_id: Option<String>,
    #[schemars(description = "Optional full SavedRequest JSON payload (backward-compatible).")]
    pub request: Option<serde_json::Value>,
    #[schemars(description = "HTTP method for an ad-hoc request (e.g. GET, POST).")]
    pub method: Option<String>,
    #[schemars(description = "Target URL for an ad-hoc request.")]
    pub url: Option<String>,
    #[serde(default)]
    #[schemars(description = "Request headers map for an ad-hoc request.")]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    #[schemars(description = "Query parameters map for an ad-hoc request.")]
    pub query_params: HashMap<String, String>,
    #[schemars(description = "Optional request body text for an ad-hoc request.")]
    pub body: Option<String>,
    #[schemars(description = "Optional Content-Type for an ad-hoc request body.")]
    pub content_type: Option<String>,
    #[serde(default)]
    #[schemars(description = "When true, route the replay request through PostGate's running local proxy (applying rules & capturing it) with PostGate CA trusted.")]
    pub through_proxy: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImportCaptureReplayInput {
    pub id: String,
    pub collection_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplayHistoryInput {
    pub limit: Option<i32>,
}

// ==================== Debug & Live CDP ====================

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DebugStartInput {
    #[schemars(description = "WebSocket port for the Chobitsu CDP debug server (default: 9229).")]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleLogsInput {
    pub session_id: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OptionalSessionInput {
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionInput {
    pub session_id: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DebugCdpSendInput {
    #[schemars(description = "Connected debug session ID (from postgate.debug.sessions).")]
    pub session_id: String,
    #[schemars(description = "CDP method name, e.g. 'Runtime.evaluate', 'DOM.getDocument', 'DOM.querySelector'.")]
    pub method: String,
    #[serde(default)]
    #[schemars(description = "CDP method parameters JSON object.")]
    pub params: Option<serde_json::Value>,
    #[schemars(description = "Timeout in milliseconds (default: 10000).")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DebugEvalJsInput {
    pub session_id: String,
    #[schemars(description = "JavaScript expression to evaluate in the connected browser page.")]
    pub expression: String,
    #[serde(default = "default_true")]
    #[schemars(description = "Await Promises returned by the expression (default: true).")]
    pub await_promise: bool,
    #[serde(default = "default_true")]
    #[schemars(description = "Return result by JSON value (default: true).")]
    pub return_by_value: bool,
    pub timeout_ms: Option<u64>,
}

// ==================== Plugins ====================

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PluginIdInput {
    pub plugin_id: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PluginLoadInput {
    pub plugin_id: String,
    #[serde(default)]
    pub config: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PluginReloadInput {
    pub plugin_id: String,
    pub config: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PluginToggleInput {
    pub plugin_id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PluginInstallNpmInput {
    pub package_name: String,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PluginInstallPathInput {
    pub source_path: String,
}

// ==================== Profiles & Sync ====================

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileExportToolInput {
    pub path: String,
    #[serde(default = "default_true")]
    pub include_rules: bool,
    #[serde(default = "default_true")]
    pub include_values: bool,
    #[serde(default = "default_true")]
    pub include_replay: bool,
    #[serde(default)]
    pub include_certificate: bool,
    #[serde(default = "default_true")]
    pub include_app_settings: bool,
    #[serde(default = "default_true")]
    pub include_sync_settings: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProfileImportToolInput {
    pub path: String,
    #[serde(default = "default_true")]
    pub include_rules: bool,
    #[serde(default = "default_true")]
    pub include_values: bool,
    #[serde(default = "default_true")]
    pub include_replay: bool,
    #[serde(default)]
    pub include_certificate: bool,
    #[serde(default = "default_true")]
    pub include_app_settings: bool,
    #[serde(default = "default_true")]
    pub include_sync_settings: bool,
    #[serde(default = "default_true")]
    pub replace_existing: bool,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncSaveSettingsInput {
    #[schemars(description = "SyncSettings JSON object ({ enabled, provider: 'cloudkit'|'icloud'|'webdav', remotePath?, webdav? }).")]
    pub settings: serde_json::Value,
}

// ==================== System & MCP ====================

#[derive(Debug, Clone, Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditEventsInput {
    pub limit: Option<i32>,
}

// ==================== Conversions ====================

impl From<CaptureSearchToolInput> for CaptureSearchInput {
    fn from(input: CaptureSearchToolInput) -> Self {
        Self {
            search: input.search,
            methods: input.methods,
            hosts: input.hosts,
            protocols: input.protocols,
            status_codes: input.status_codes,
            content_types: input.content_types,
            has_rules: input.has_rules,
            since: input.since,
            until: input.until,
            cursor: input.cursor,
            limit: input.limit,
            redact: input.redact,
        }
    }
}

impl From<CaptureWaitToolInput> for CaptureWaitInput {
    fn from(input: CaptureWaitToolInput) -> Self {
        Self {
            search: input.search,
            methods: input.methods,
            hosts: input.hosts,
            protocols: input.protocols,
            status_codes: input.status_codes,
            content_types: input.content_types,
            has_rules: input.has_rules,
            since: input.since,
            completed_only: input.completed_only,
            timeout_ms: input.timeout_ms,
            redact: input.redact,
        }
    }
}

impl From<RuleExplainToolInput> for RuleExplainInput {
    fn from(input: RuleExplainToolInput) -> Self {
        Self {
            url: input.url,
            method: input.method,
            headers: input.headers,
            client_ip: input.client_ip,
            response_status: input.response_status,
            response_headers: input.response_headers,
            candidate_rules: input.candidate_rules,
        }
    }
}

impl TryFrom<CaptureBodyToolInput> for CaptureBodyInput {
    type Error = String;

    fn try_from(input: CaptureBodyToolInput) -> Result<Self, Self::Error> {
        Ok(Self {
            id: input.id,
            side: match input.side.as_str() {
                "request" => CaptureBodySide::Request,
                "response" => CaptureBodySide::Response,
                other => return Err(format!("Invalid body side '{}'", other)),
            },
            source: match input.source.as_deref().unwrap_or("auto") {
                "auto" => CaptureBodySource::Auto,
                "memory" => CaptureBodySource::Memory,
                "persisted" => CaptureBodySource::Persisted,
                other => return Err(format!("Invalid body source '{}'", other)),
            },
            encoding: match input.encoding.as_deref().unwrap_or("auto") {
                "auto" => CaptureBodyEncoding::Auto,
                "utf8" => CaptureBodyEncoding::Utf8,
                "base64" => CaptureBodyEncoding::Base64,
                other => return Err(format!("Invalid body encoding '{}'", other)),
            },
            max_bytes: input.max_bytes,
            redact: input.redact,
        })
    }
}

pub fn build_request_body(
    body: Option<String>,
    content_type: Option<String>,
    raw_body: Option<serde_json::Value>,
) -> Result<RequestBody, String> {
    if let Some(raw) = raw_body {
        return serde_json::from_value(raw)
            .map_err(|e| format!("Invalid rawBody payload: {e}"));
    }
    let Some(content) = body else {
        return Ok(RequestBody::None);
    };
    let ct = content_type.unwrap_or_else(|| {
        let trimmed = content.trim();
        if (trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        {
            "application/json".to_string()
        } else {
            "text/plain".to_string()
        }
    });
    if ct.to_ascii_lowercase().contains("json") {
        Ok(RequestBody::Json { content })
    } else {
        Ok(RequestBody::Raw {
            content,
            content_type: ct,
        })
    }
}

pub fn map_to_kv_pairs(map: HashMap<String, String>) -> Vec<KeyValuePair> {
    let mut pairs: Vec<KeyValuePair> = map
        .into_iter()
        .map(|(key, value)| KeyValuePair {
            key,
            value,
            enabled: true,
            description: None,
        })
        .collect();
    pairs.sort_by(|a, b| a.key.cmp(&b.key));
    pairs
}

pub fn build_adhoc_saved_request(input: ReplayExecuteInput) -> Result<SavedRequest, String> {
    if let Some(raw) = input.request {
        return serde_json::from_value(raw)
            .map_err(|e| format!("Invalid replay request object: {e}"));
    }
    let url = input.url.ok_or_else(|| {
        "Provide either 'savedRequestId', 'url' (for an ad-hoc request), or 'request'".to_string()
    })?;
    let method = input
        .method
        .unwrap_or_else(|| "GET".to_string())
        .to_ascii_uppercase();
    let body = build_request_body(input.body, input.content_type, None)?;
    let now = chrono::Utc::now().timestamp_millis();
    Ok(SavedRequest {
        id: String::new(),
        name: format!("{method} {url}"),
        collection_id: None,
        method,
        url,
        headers: map_to_kv_pairs(input.headers),
        query_params: map_to_kv_pairs(input.query_params),
        body,
        created_at: now,
        updated_at: now,
    })
}

fn default_true() -> bool {
    true
}

fn default_get() -> String {
    "GET".to_string()
}
