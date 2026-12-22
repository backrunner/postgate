use crate::error::{PostGateError, Result};
use crate::mcp::{
    all_known_scopes, McpAuditEvent, McpClient, McpClientAuthRecord, SCOPE_BODY_READ,
    SCOPE_CAPTURE_EXPORT, SCOPE_CAPTURE_READ, SCOPE_CERT_READ, SCOPE_CERT_WRITE,
    SCOPE_DEBUG_CONTROL, SCOPE_DEBUG_EVAL, SCOPE_DEBUG_READ, SCOPE_HISTORY_DELETE,
    SCOPE_MCP_ADMIN, SCOPE_PLUGIN_READ, SCOPE_PLUGIN_WRITE, SCOPE_PROFILE_READ,
    SCOPE_PROFILE_WRITE, SCOPE_PROXY_CONTROL, SCOPE_PROXY_READ, SCOPE_REPLAY_EXECUTE,
    SCOPE_REPLAY_READ, SCOPE_REPLAY_WRITE, SCOPE_RULES_READ, SCOPE_RULES_WRITE,
    SCOPE_SYSTEM_READ, SCOPE_VALUES_READ, SCOPE_VALUES_WRITE,
};
use crate::state::AppState;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use uuid::Uuid;

const TOUCH_THROTTLE_MS: i64 = 30_000;

pub fn generate_token() -> String {
    format!(
        "pgmcp_{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

pub fn generate_salt() -> String {
    Uuid::new_v4().simple().to_string()
}

pub fn hash_token(salt: &str, token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(b":");
    hasher.update(token.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{:02x}", byte))
        .collect()
}

pub fn validate_scopes(scopes: Vec<String>) -> Result<Vec<String>> {
    let known: HashSet<_> = all_known_scopes().into_iter().collect();
    let mut normalized = Vec::new();
    for scope in scopes {
        let scope = scope.trim().to_string();
        if scope.is_empty() {
            continue;
        }
        if !known.contains(&scope) {
            return Err(PostGateError::InvalidState(format!(
                "Unknown MCP scope '{}'",
                scope
            )));
        }
        if !normalized.contains(&scope) {
            normalized.push(scope);
        }
    }
    Ok(normalized)
}

pub async fn authenticate_bearer(
    state: &Arc<AppState>,
    authorization: Option<&str>,
) -> Result<McpClient> {
    let token = authorization
        .and_then(|value| {
            let (scheme, rest) = value.trim().split_once(char::is_whitespace)?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then(|| rest.trim())
                .filter(|t| !t.is_empty())
        })
        .ok_or_else(|| PostGateError::InvalidState("Missing MCP bearer token".into()))?;

    let db = state.get_database().await?;
    let records = db.get_mcp_client_auth_records().await?;
    let now = chrono::Utc::now().timestamp_millis();

    for record in records {
        if token_matches(&record, token) {
            let should_touch = record
                .client
                .last_seen_at
                .map(|ts| now - ts >= TOUCH_THROTTLE_MS)
                .unwrap_or(true);
            if should_touch {
                let _ = db.touch_mcp_client(&record.client.id).await;
            }
            return Ok(record.client);
        }
    }

    Err(PostGateError::InvalidState(
        "Invalid MCP bearer token".into(),
    ))
}

pub(crate) fn token_matches(record: &McpClientAuthRecord, token: &str) -> bool {
    let candidate = hash_token(&record.token_salt, token);
    let a = candidate.as_bytes();
    let b = record.token_hash.as_bytes();
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

pub fn required_scopes_for_tool(name: &str) -> Vec<&'static str> {
    match name {
        // Proxy
        "postgate.proxy.status"
        | "postgate.proxy.get_persistence"
        | "postgate.proxy.get_local_ips" => vec![SCOPE_PROXY_READ],
        "postgate.proxy.start"
        | "postgate.proxy.stop"
        | "postgate.proxy.set_persistence"
        | "postgate.proxy.clear_dns_cache" => vec![SCOPE_PROXY_CONTROL],

        // Rules
        "postgate.rules.list_groups"
        | "postgate.rules.get_group"
        | "postgate.rules.validate"
        | "postgate.rules.explain"
        | "postgate.rules.has_active_debug" => vec![SCOPE_RULES_READ],
        "postgate.rules.upsert_group"
        | "postgate.rules.append_lines"
        | "postgate.rules.remove_lines"
        | "postgate.rules.toggle_group"
        | "postgate.rules.delete_group"
        | "postgate.rules.import_whistle" => vec![SCOPE_RULES_WRITE],

        // Values
        "postgate.values.list" | "postgate.values.get" => vec![SCOPE_VALUES_READ],
        "postgate.values.save" | "postgate.values.rename" | "postgate.values.delete" => {
            vec![SCOPE_VALUES_WRITE]
        }

        // Capture & Streams
        "postgate.capture.search"
        | "postgate.capture.get"
        | "postgate.capture.wait"
        | "postgate.capture.history_count"
        | "postgate.capture.list_streams" => vec![SCOPE_CAPTURE_READ],
        "postgate.capture.get_body"
        | "postgate.capture.diff"
        | "postgate.capture.get_stream_messages"
        | "postgate.capture.wait_stream_message" => vec![SCOPE_CAPTURE_READ, SCOPE_BODY_READ],
        "postgate.capture.to_curl" | "postgate.capture.export_har" => {
            vec![SCOPE_CAPTURE_READ, SCOPE_BODY_READ, SCOPE_CAPTURE_EXPORT]
        }
        "postgate.capture.clear_memory"
        | "postgate.capture.clear_history"
        | "postgate.capture.clear_history_before" => vec![SCOPE_HISTORY_DELETE],

        // Replay
        "postgate.replay.get_tree"
        | "postgate.replay.list_collections"
        | "postgate.replay.list_requests"
        | "postgate.replay.get_request"
        | "postgate.replay.history" => vec![SCOPE_REPLAY_READ],
        "postgate.replay.create_collection"
        | "postgate.replay.update_collection"
        | "postgate.replay.delete_collection"
        | "postgate.replay.create_request"
        | "postgate.replay.update_request"
        | "postgate.replay.delete_request"
        | "postgate.replay.move_request"
        | "postgate.replay.duplicate_request"
        | "postgate.replay.clear_history" => vec![SCOPE_REPLAY_WRITE],
        "postgate.replay.execute" => vec![SCOPE_REPLAY_EXECUTE],
        "postgate.replay.import_capture" => {
            vec![SCOPE_CAPTURE_READ, SCOPE_BODY_READ, SCOPE_REPLAY_WRITE]
        }

        // Debug & Live CDP
        "postgate.debug.status"
        | "postgate.debug.sessions"
        | "postgate.debug.console_logs"
        | "postgate.debug.page_errors"
        | "postgate.debug.network_requests" => vec![SCOPE_DEBUG_READ],
        "postgate.debug.start"
        | "postgate.debug.stop"
        | "postgate.debug.clear_console_logs"
        | "postgate.debug.clear_all"
        | "postgate.debug.remove_session" => vec![SCOPE_DEBUG_CONTROL],
        "postgate.debug.cdp_send" | "postgate.debug.eval_js" => vec![SCOPE_DEBUG_EVAL],

        // Certificates
        "postgate.cert.get" | "postgate.cert.export" => vec![SCOPE_CERT_READ],
        "postgate.cert.install" | "postgate.cert.clear_cache" => vec![SCOPE_CERT_WRITE],

        // Plugins
        "postgate.plugins.list"
        | "postgate.plugins.get"
        | "postgate.plugins.panels"
        | "postgate.plugins.get_dir" => vec![SCOPE_PLUGIN_READ],
        "postgate.plugins.discover"
        | "postgate.plugins.load"
        | "postgate.plugins.unload"
        | "postgate.plugins.toggle"
        | "postgate.plugins.reload"
        | "postgate.plugins.install_npm"
        | "postgate.plugins.install_path"
        | "postgate.plugins.uninstall" => vec![SCOPE_PLUGIN_WRITE],

        // Profiles & Sync
        "postgate.profile.inspect" | "postgate.profile.export" | "postgate.sync.status" => {
            vec![SCOPE_PROFILE_READ]
        }
        "postgate.profile.import"
        | "postgate.sync.save_settings"
        | "postgate.sync.push"
        | "postgate.sync.pull" => vec![SCOPE_PROFILE_WRITE],

        // System & MCP Self-Management
        "postgate.system.capabilities" | "postgate.system.show_window" => vec![SCOPE_SYSTEM_READ],
        "postgate.mcp.status"
        | "postgate.mcp.list_clients"
        | "postgate.mcp.audit_events"
        | "postgate.mcp.client_config" => vec![SCOPE_MCP_ADMIN],

        _ => vec![SCOPE_MCP_ADMIN],
    }
}

/// Scopes for a concrete call: the tool's own scopes plus those its arguments
/// imply. A profile export copies other domains into a file the caller can read.
pub fn required_scopes_for_call(
    name: &str,
    arguments: Option<&serde_json::Value>,
) -> Vec<&'static str> {
    let mut scopes = required_scopes_for_tool(name);
    if name == "postgate.profile.export" {
        // The defaults match `ProfileExportToolInput`.
        let included = |key: &str, default: bool| {
            arguments
                .and_then(|args| args.get(key))
                .map_or(default, |value| value.as_bool().unwrap_or(true))
        };
        for (key, default, scope) in [
            ("includeRules", true, SCOPE_RULES_READ),
            ("includeValues", true, SCOPE_VALUES_READ),
            ("includeReplay", true, SCOPE_REPLAY_READ),
            // The export contains the CA private key, which `cert:read` never reveals.
            ("includeCertificate", false, SCOPE_CERT_WRITE),
        ] {
            if included(key, default) {
                scopes.push(scope);
            }
        }
    }
    scopes
}

pub fn required_scopes_for_resource(uri: &str) -> Vec<&'static str> {
    if uri == "postgate://proxy/status" {
        vec![SCOPE_PROXY_READ]
    } else if uri == "postgate://rules/groups" || uri.starts_with("postgate://rules/groups/") {
        vec![SCOPE_RULES_READ]
    } else if uri == "postgate://values/all" || uri.starts_with("postgate://values/") {
        vec![SCOPE_VALUES_READ]
    } else if uri == "postgate://captures/recent"
        || uri.starts_with("postgate://captures/")
        || uri == "postgate://streams/recent"
    {
        vec![SCOPE_CAPTURE_READ]
    } else if uri.starts_with("postgate://streams/") {
        vec![SCOPE_CAPTURE_READ, SCOPE_BODY_READ]
    } else if uri == "postgate://replay/tree" || uri.starts_with("postgate://replay/") {
        vec![SCOPE_REPLAY_READ]
    } else if uri == "postgate://debug/sessions" || uri.starts_with("postgate://debug/sessions/") {
        vec![SCOPE_DEBUG_READ]
    } else if uri == "postgate://cert/ca" {
        vec![SCOPE_CERT_READ]
    } else if uri == "postgate://plugins/list" {
        vec![SCOPE_PLUGIN_READ]
    } else if uri == "postgate://system/capabilities" {
        vec![SCOPE_SYSTEM_READ]
    } else {
        vec![SCOPE_MCP_ADMIN]
    }
}

pub fn has_required_scopes(client: &McpClient, required: &[&str]) -> bool {
    if client.scopes.iter().any(|owned| owned == SCOPE_MCP_ADMIN) {
        // `mcp:admin` still checks explicit scopes unless all scopes are granted;
        // check explicitly so least-privilege tokens remain strictly enforced.
    }
    required
        .iter()
        .all(|scope| client.scopes.iter().any(|owned| owned == scope))
}

pub fn missing_scopes<'a>(client: &McpClient, required: &[&'a str]) -> Vec<&'a str> {
    required
        .iter()
        .copied()
        .filter(|scope| !client.scopes.iter().any(|owned| owned == scope))
        .collect()
}

pub async fn audit_mcp(
    state: &Arc<AppState>,
    client_id: Option<String>,
    operation: impl Into<String>,
    target: Option<String>,
    allowed: bool,
    detail: Option<String>,
) {
    let event = McpAuditEvent {
        id: Uuid::new_v4().to_string(),
        timestamp: chrono::Utc::now().timestamp_millis(),
        client_id,
        operation: operation.into(),
        target,
        allowed,
        detail,
    };

    match state.get_database().await {
        Ok(db) => {
            if let Err(e) = db.insert_mcp_audit_event(&event).await {
                tracing::warn!("Failed to record MCP audit event: {}", e);
            }
        }
        Err(e) => tracing::warn!("Failed to open DB for MCP audit event: {}", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn profile_export_requires_the_scopes_of_included_sections() {
        let name = "postgate.profile.export";
        assert_eq!(
            required_scopes_for_call(name, Some(&json!({ "path": "/tmp/p.json" }))),
            [
                SCOPE_PROFILE_READ,
                SCOPE_RULES_READ,
                SCOPE_VALUES_READ,
                SCOPE_REPLAY_READ
            ]
        );
        assert_eq!(
            required_scopes_for_call(
                name,
                Some(&json!({
                    "includeRules": false,
                    "includeValues": false,
                    "includeReplay": false,
                    "includeCertificate": true,
                }))
            ),
            [SCOPE_PROFILE_READ, SCOPE_CERT_WRITE]
        );
        assert_eq!(
            required_scopes_for_call("postgate.profile.inspect", None),
            [SCOPE_PROFILE_READ]
        );
    }

    #[test]
    fn stream_contents_require_body_scope_but_listing_does_not() {
        let both = [SCOPE_CAPTURE_READ, SCOPE_BODY_READ];
        assert_eq!(
            required_scopes_for_tool("postgate.capture.get_stream_messages"),
            both
        );
        assert_eq!(
            required_scopes_for_tool("postgate.capture.wait_stream_message"),
            both
        );
        assert_eq!(required_scopes_for_resource("postgate://streams/abc"), both);
        assert_eq!(
            required_scopes_for_resource("postgate://streams/recent"),
            [SCOPE_CAPTURE_READ]
        );
        assert_eq!(
            required_scopes_for_tool("postgate.capture.list_streams"),
            [SCOPE_CAPTURE_READ]
        );
    }
}
