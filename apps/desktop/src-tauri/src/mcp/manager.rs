use crate::api::PostGateApi;
use crate::error::{PostGateError, Result};
use crate::mcp::auth::{
    audit_mcp, authenticate_bearer, generate_salt, generate_token, has_required_scopes, hash_token,
    missing_scopes, required_scopes_for_call, required_scopes_for_resource, token_matches,
    validate_scopes,
};
use crate::mcp::discovery::{
    read_session_file, remove_session_file, session_file_path, write_session_file,
    LocalSessionDescriptor, AUTO_DISCOVERY_CLIENT_NAME,
};
use crate::mcp::server::PostGateMcpServer;
use crate::mcp::{
    all_known_scopes, default_client_scopes, CreateMcpClientInput, CreatedMcpClient, McpClient,
    McpClientAuthRecord, McpClientConfig, McpStatus,
};
use crate::state::AppState;
use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{header, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Router,
};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_MCP_REQUEST_BYTES: usize = 16 * 1024 * 1024;

pub struct McpRuntime {
    pub port: u16,
    pub allowed_origins: Vec<String>,
    cancellation: CancellationToken,
    handle: JoinHandle<()>,
}

impl McpRuntime {
    pub async fn stop(self) {
        self.cancellation.cancel();
        if let Err(e) = self.handle.await {
            tracing::warn!("MCP server task join failed: {}", e);
        }
    }
}

#[derive(Clone)]
struct McpHttpState {
    state: Arc<AppState>,
    port: u16,
    allowed_origins: Vec<String>,
}

pub async fn start_runtime(
    state: Arc<AppState>,
    port: u16,
    allowed_origins: Vec<String>,
) -> Result<McpRuntime> {
    validate_port(port)?;
    let addr: SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .map_err(|e| PostGateError::InvalidState(format!("Invalid MCP address: {}", e)))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| PostGateError::InvalidState(format!("Failed to bind MCP server: {}", e)))?;

    let cancellation = CancellationToken::new();
    let api = PostGateApi::new(Arc::clone(&state));
    let service: StreamableHttpService<PostGateMcpServer, LocalSessionManager> =
        StreamableHttpService::new(
            move || Ok(PostGateMcpServer::new(api.clone())),
            Default::default(),
            StreamableHttpServerConfig::default()
                .with_allowed_hosts([
                    "localhost".to_string(),
                    "127.0.0.1".to_string(),
                    "::1".to_string(),
                    format!("localhost:{port}"),
                    format!("127.0.0.1:{port}"),
                ])
                .with_allowed_origins(loopback_origins(port, &allowed_origins))
                .with_cancellation_token(cancellation.child_token()),
        );

    let http_state = McpHttpState {
        state,
        port,
        allowed_origins: allowed_origins.clone(),
    };
    let router = Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn_with_state(
            http_state,
            mcp_auth_middleware,
        ));

    let shutdown = cancellation.clone();
    let handle = tokio::spawn(async move {
        tracing::info!("PostGate MCP server listening on http://{addr}/mcp");
        if let Err(e) = axum::serve(listener, router)
            .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
            .await
        {
            tracing::error!("MCP server failed: {}", e);
        }
    });

    Ok(McpRuntime {
        port,
        allowed_origins,
        cancellation,
        handle,
    })
}

pub async fn status(state: &Arc<AppState>, error: Option<String>) -> Result<McpStatus> {
    let settings = state.get_database().await?.get_mcp_settings().await?;
    let (running, port) = {
        let guard = state.mcp_runtime.read().await;
        match guard.as_ref() {
            Some(runtime) => (true, runtime.port),
            None => (false, settings.port),
        }
    };
    let client_count = state.get_database().await?.get_mcp_clients().await?.len();
    let session_file = running
        .then(session_file_path)
        .flatten()
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string());

    Ok(McpStatus {
        enabled: settings.enabled,
        running,
        port,
        endpoint: endpoint(port),
        client_count,
        session_file,
        error,
    })
}

pub async fn start_server(
    state: Arc<AppState>,
    port: Option<u16>,
    allowed_origins: Option<Vec<String>>,
) -> Result<McpStatus> {
    let db = state.get_database().await?;
    let mut settings = db.get_mcp_settings().await?;
    if let Some(port) = port {
        validate_port(port)?;
        settings.port = port;
    }
    if let Some(origins) = allowed_origins {
        settings.allowed_origins = origins;
    }
    settings.enabled = true;

    let already_matches = {
        let runtime_guard = state.mcp_runtime.read().await;
        runtime_guard.as_ref().is_some_and(|runtime| {
            runtime.port == settings.port && runtime.allowed_origins == settings.allowed_origins
        })
    };

    if already_matches {
        db.save_mcp_settings(&settings).await?;
        let _ = ensure_local_discovery_session(&state, settings.port).await;
        return status(&state, None).await;
    }

    stop_server(Arc::clone(&state), false).await?;
    let runtime = start_runtime(
        Arc::clone(&state),
        settings.port,
        settings.allowed_origins.clone(),
    )
    .await?;
    *state.mcp_runtime.write().await = Some(runtime);
    db.save_mcp_settings(&settings).await?;

    if let Err(err) = ensure_local_discovery_session(&state, settings.port).await {
        tracing::warn!("Failed to publish ~/.postgate/session.json: {}", err);
    }

    status(&state, None).await
}

/// Publish the local auto-discovery client's bearer token into the owner-only
/// (`0600`) `~/.postgate/session.json` file.
async fn ensure_local_discovery_session(state: &Arc<AppState>, port: u16) -> Result<()> {
    let Some((client_id, token)) =
        resolve_discovery_credentials(state, read_session_file().as_ref()).await?
    else {
        tracing::info!(
            "The '{}' MCP client is revoked; not publishing a local session file",
            AUTO_DISCOVERY_CLIENT_NAME
        );
        remove_session_file(false);
        return Ok(());
    };

    let desc = LocalSessionDescriptor {
        version: 1,
        pid: std::process::id(),
        endpoint: endpoint(port),
        port,
        client_id,
        client_name: AUTO_DISCOVERY_CLIENT_NAME.to_string(),
        token,
        ca_cert_path: Some(
            state
                .data_dir
                .join("ca.crt")
                .to_string_lossy()
                .to_string(),
        ),
        updated_at: chrono::Utc::now().timestamp_millis(),
    };
    write_session_file(&desc)
        .map_err(|e| PostGateError::Storage(format!("Failed to write MCP session file: {e}")))?;
    Ok(())
}

/// Return `(client_id, token)` of the auto-discovery client, creating it with
/// full scopes the first time. The user's choices in Settings win afterwards:
/// scopes are never changed here, and a revoked client is not replaced (`None`).
/// Creating a client with the same name turns auto-discovery on again.
async fn resolve_discovery_credentials(
    state: &Arc<AppState>,
    session: Option<&LocalSessionDescriptor>,
) -> Result<Option<(String, String)>> {
    let db = state.get_database().await?;
    let records = db.get_mcp_client_auth_records().await?;

    // Reuse the published token while it still belongs to the active client.
    if let Some(desc) = session {
        let reusable = records.iter().any(|record| {
            record.client.id == desc.client_id
                && record.client.name == AUTO_DISCOVERY_CLIENT_NAME
                && token_matches(record, &desc.token)
        });
        if reusable {
            return Ok(Some((desc.client_id.clone(), desc.token.clone())));
        }
    }

    // The session file is removed on exit, so an existing client gets a new token.
    if let Some(existing) = records
        .iter()
        .find(|r| r.client.name == AUTO_DISCOVERY_CLIENT_NAME)
    {
        let token = generate_token();
        let salt = generate_salt();
        let hash = hash_token(&salt, &token);
        db.rotate_mcp_client_token(&existing.client.id, &salt, &hash)
            .await?;
        return Ok(Some((existing.client.id.clone(), token)));
    }

    let revoked = db
        .get_mcp_clients()
        .await?
        .iter()
        .any(|client| client.name == AUTO_DISCOVERY_CLIENT_NAME);
    if revoked {
        return Ok(None);
    }

    let created = create_client(
        state,
        CreateMcpClientInput {
            name: AUTO_DISCOVERY_CLIENT_NAME.to_string(),
            scopes: all_known_scopes(),
        },
    )
    .await?;
    Ok(Some((created.client.id, created.token)))
}

fn validate_port(port: u16) -> Result<()> {
    if port == 0 {
        return Err(PostGateError::InvalidState(
            "MCP port must be between 1 and 65535".into(),
        ));
    }
    Ok(())
}

pub async fn stop_server(state: Arc<AppState>, update_settings: bool) -> Result<McpStatus> {
    if let Some(runtime) = state.mcp_runtime.write().await.take() {
        runtime.stop().await;
    }

    remove_session_file(false);

    if update_settings {
        let db = state.get_database().await?;
        let mut settings = db.get_mcp_settings().await?;
        settings.enabled = false;
        db.save_mcp_settings(&settings).await?;
    }

    status(&state, None).await
}

pub async fn create_client(
    state: &Arc<AppState>,
    input: CreateMcpClientInput,
) -> Result<CreatedMcpClient> {
    let scopes = if input.scopes.is_empty() {
        default_client_scopes()
    } else {
        validate_scopes(input.scopes)?
    };
    let token = generate_token();
    let token_salt = generate_salt();
    let token_hash = hash_token(&token_salt, &token);
    let now = chrono::Utc::now().timestamp_millis();
    let client = McpClient {
        id: Uuid::new_v4().to_string(),
        name: input.name,
        scopes,
        revoked: false,
        created_at: now,
        updated_at: now,
        last_seen_at: None,
    };
    let record = McpClientAuthRecord {
        client: client.clone(),
        token_salt,
        token_hash,
    };
    let db = state.get_database().await?;
    db.save_mcp_client_auth_record(&record).await?;

    let port = db.get_mcp_settings().await?.port;
    let endpoint = endpoint(port);
    Ok(CreatedMcpClient {
        client,
        token: token.clone(),
        endpoint: endpoint.clone(),
        streamable_http_config: streamable_http_config(&endpoint, Some(&token)),
        stdio_config: stdio_config(&endpoint, Some(&token)),
    })
}

pub async fn rotate_client_token(
    state: &Arc<AppState>,
    id: &str,
) -> Result<Option<CreatedMcpClient>> {
    let token = generate_token();
    let token_salt = generate_salt();
    let token_hash = hash_token(&token_salt, &token);
    let db = state.get_database().await?;
    let Some(client) = db
        .rotate_mcp_client_token(id, &token_salt, &token_hash)
        .await?
    else {
        return Ok(None);
    };
    let port = db.get_mcp_settings().await?.port;
    let ep = endpoint(port);

    // If the rotated client is the active local auto-discovery client, update
    // `~/.postgate/session.json` seamlessly.
    if client.name == AUTO_DISCOVERY_CLIENT_NAME && state.mcp_runtime.read().await.is_some() {
        let desc = LocalSessionDescriptor {
            version: 1,
            pid: std::process::id(),
            endpoint: ep.clone(),
            port,
            client_id: client.id.clone(),
            client_name: client.name.clone(),
            token: token.clone(),
            ca_cert_path: Some(
                state
                    .data_dir
                    .join("ca.crt")
                    .to_string_lossy()
                    .to_string(),
            ),
            updated_at: chrono::Utc::now().timestamp_millis(),
        };
        let _ = write_session_file(&desc);
    }

    Ok(Some(CreatedMcpClient {
        client,
        token: token.clone(),
        endpoint: ep.clone(),
        streamable_http_config: streamable_http_config(&ep, Some(&token)),
        stdio_config: stdio_config(&ep, Some(&token)),
    }))
}

pub async fn client_config(state: &Arc<AppState>) -> Result<McpClientConfig> {
    let ep = endpoint(state.get_database().await?.get_mcp_settings().await?.port);
    let session_file = session_file_path().map(|p| p.to_string_lossy().to_string());
    Ok(McpClientConfig {
        endpoint: ep.clone(),
        session_file,
        streamable_http_config: streamable_http_config(&ep, None),
        stdio_config: stdio_config(&ep, None),
    })
}

fn endpoint(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

fn streamable_http_config(endpoint: &str, token: Option<&str>) -> serde_json::Value {
    match token {
        Some(token) => json!({
            "type": "streamable-http",
            "url": endpoint,
            "headers": { "Authorization": format!("Bearer {token}") }
        }),
        None => json!({
            "type": "streamable-http",
            "url": endpoint
        }),
    }
}

fn resolve_cli_command() -> String {
    let bin_name = if cfg!(windows) {
        "postgate-cli.exe"
    } else {
        "postgate-cli"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return sibling.to_string_lossy().to_string();
            }
        }
    }
    "postgate-cli".to_string()
}

fn stdio_config(endpoint: &str, token: Option<&str>) -> serde_json::Value {
    let command = resolve_cli_command();
    match token {
        Some(token) => json!({
            "command": command,
            "args": ["mcp", "stdio"],
            "env": {
                "POSTGATE_MCP_ENDPOINT": endpoint,
                "POSTGATE_MCP_TOKEN": token
            }
        }),
        None => json!({
            "command": command,
            "args": ["mcp", "stdio"]
        }),
    }
}

fn jsonrpc_error_response(
    status: StatusCode,
    id: serde_json::Value,
    code: i64,
    message: String,
    data: Option<serde_json::Value>,
) -> Response {
    let mut err_obj = json!({
        "code": code,
        "message": message,
    });
    if let Some(d) = data {
        err_obj["data"] = d;
    }
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": err_obj,
    });
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

async fn mcp_auth_middleware(
    State(http_state): State<McpHttpState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if !origin_allowed(&http_state, req.headers()) {
        return jsonrpc_error_response(
            StatusCode::FORBIDDEN,
            serde_json::Value::Null,
            -32003,
            "Origin is not allowed".into(),
            None,
        );
    }

    let auth_header = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let client = match authenticate_bearer(&http_state.state, auth_header.as_deref()).await {
        Ok(client) => client,
        Err(e) => {
            audit_mcp(
                &http_state.state,
                None,
                "auth",
                None,
                false,
                Some(e.to_string()),
            )
            .await;
            return jsonrpc_error_response(
                StatusCode::UNAUTHORIZED,
                serde_json::Value::Null,
                -32001,
                format!("Unauthorized: {e}"),
                None,
            );
        }
    };

    let (parts, body) = req.into_parts();
    let bytes = match to_bytes(body, MAX_MCP_REQUEST_BYTES).await {
        Ok(bytes) => bytes,
        Err(e) => {
            return jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                serde_json::Value::Null,
                -32700,
                format!("Failed to read MCP request body: {e}"),
                None,
            );
        }
    };

    // Inspect BOTH single JSON-RPC objects AND JSON-RPC batch arrays so batch
    // requests can NEVER bypass scope checks or audit logging.
    let decisions = inspect_scope_decisions(&bytes);
    for decision in decisions {
        let allowed = has_required_scopes(&client, &decision.required_scopes);
        let missing = if allowed {
            Vec::new()
        } else {
            missing_scopes(&client, &decision.required_scopes)
        };
        audit_mcp(
            &http_state.state,
            Some(client.id.clone()),
            decision.operation.clone(),
            decision.target.clone(),
            allowed,
            (!allowed).then(|| format!("Missing required scope(s): {}", missing.join(", "))),
        )
        .await;
        if !allowed {
            return jsonrpc_error_response(
                StatusCode::FORBIDDEN,
                decision.request_id,
                -32003,
                format!(
                    "Insufficient MCP client scope for '{}'. Missing: {}",
                    decision.target.as_deref().unwrap_or(&decision.operation),
                    missing.join(", ")
                ),
                Some(json!({
                    "missingScopes": missing,
                    "operation": decision.operation,
                    "target": decision.target,
                })),
            );
        }
    }

    let req = Request::from_parts(parts, Body::from(bytes));
    next.run(req).await
}

struct ScopeDecision {
    request_id: serde_json::Value,
    operation: String,
    target: Option<String>,
    required_scopes: Vec<&'static str>,
}

fn inspect_scope_decisions(bytes: &[u8]) -> Vec<ScopeDecision> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    match value {
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(inspect_single_rpc_object)
            .collect(),
        obj @ serde_json::Value::Object(_) => inspect_single_rpc_object(&obj).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn inspect_single_rpc_object(value: &serde_json::Value) -> Option<ScopeDecision> {
    let method = value.get("method")?.as_str()?;
    let request_id = value.get("id").cloned().unwrap_or(serde_json::Value::Null);
    match method {
        "tools/call" => {
            let name = value.get("params")?.get("name")?.as_str()?;
            Some(ScopeDecision {
                request_id,
                operation: "tools/call".to_string(),
                target: Some(name.to_string()),
                required_scopes: required_scopes_for_call(
                    name,
                    value.get("params").and_then(|params| params.get("arguments")),
                ),
            })
        }
        "resources/read" => {
            let uri = value.get("params")?.get("uri")?.as_str()?;
            Some(ScopeDecision {
                request_id,
                operation: "resources/read".to_string(),
                target: Some(uri.to_string()),
                required_scopes: required_scopes_for_resource(uri),
            })
        }
        _ => None,
    }
}

fn origin_allowed(http_state: &McpHttpState, headers: &axum::http::HeaderMap) -> bool {
    let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return true;
    };

    loopback_origins(http_state.port, &http_state.allowed_origins)
        .iter()
        .any(|allowed| allowed == origin)
}

fn loopback_origins(port: u16, configured: &[String]) -> Vec<String> {
    let mut origins = vec![
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
    ];
    for origin in configured {
        if !origins.contains(origin) {
            origins.push(origin.clone());
        }
    }
    origins
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::auth::required_scopes_for_tool;

    #[tokio::test]
    async fn auto_discovery_keeps_user_scopes_and_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());
        let db = state.get_database().await.unwrap();

        let (id, _) = resolve_discovery_credentials(&state, None)
            .await
            .unwrap()
            .unwrap();
        let scopes = vec![crate::mcp::SCOPE_PROXY_READ.to_string()];
        db.update_mcp_client_scopes(&id, &scopes).await.unwrap();

        // Next launch without a session file: new token, same client and scopes.
        let (same_id, token) = resolve_discovery_credentials(&state, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(same_id, id);
        let bearer = format!("Bearer {token}");
        let client = authenticate_bearer(&state, Some(&bearer)).await.unwrap();
        assert_eq!(client.scopes, scopes);

        db.revoke_mcp_client(&id).await.unwrap();
        assert!(resolve_discovery_credentials(&state, None)
            .await
            .unwrap()
            .is_none());
        assert_eq!(db.get_mcp_clients().await.unwrap().len(), 1);
    }

    #[test]
    fn mcp_listener_rejects_port_zero() {
        assert!(validate_port(0).is_err());
        assert!(validate_port(18999).is_ok());
    }

    #[test]
    fn batch_jsonrpc_payload_enforces_scopes_for_every_call() {
        let batch = serde_json::to_vec(&json!([
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "postgate.proxy.status", "arguments": {} }
            },
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "postgate.capture.clear_history", "arguments": {} }
            }
        ]))
        .unwrap();

        let decisions = inspect_scope_decisions(&batch);
        assert_eq!(decisions.len(), 2);
        assert_eq!(decisions[0].required_scopes, vec![crate::mcp::SCOPE_PROXY_READ]);
        assert_eq!(
            decisions[1].required_scopes,
            vec![crate::mcp::SCOPE_HISTORY_DELETE]
        );
    }

    #[test]
    fn every_registered_mcp_tool_has_explicit_scope_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());
        let server = PostGateMcpServer::new(PostGateApi::new(state));
        let tools = server.list_registered_tool_names();
        assert!(
            tools.len() >= 90,
            "Expected >= 90 full-domain MCP tools, found {}",
            tools.len()
        );
        for name in tools {
            let scopes = required_scopes_for_tool(&name);
            assert!(
                !scopes.is_empty(),
                "Tool '{name}' must require at least one scope"
            );
            if !name.starts_with("postgate.mcp.") {
                assert!(
                    !scopes.contains(&crate::mcp::SCOPE_MCP_ADMIN),
                    "Non-admin tool '{name}' fell through to SCOPE_MCP_ADMIN; add explicit arm in mcp/auth.rs"
                );
            }
        }
    }

    #[tokio::test]
    async fn e2e_mcp_full_domain_discovery_and_scope_enforcement() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());

        // Pick ephemeral unused ports for MCP server, local proxy, and mock upstream.
        let mcp_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let proxy_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };

        // Start a tiny local HTTP upstream for Replay-through-Proxy + Capture Wait E2E.
        let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();
        let upstream_task = tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/echo",
                axum::routing::get(|headers: axum::http::HeaderMap| async move {
                    let injected = headers
                        .get("x-agent-rule")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("none")
                        .to_string();
                    axum::Json(json!({ "ok": true, "injected": injected }))
                }),
            );
            let _ = axum::serve(upstream_listener, app).await;
        });

        // Start MCP server directly on ephemeral port and create full-scope + read-only clients.
        let runtime = start_runtime(Arc::clone(&state), mcp_port, vec![])
            .await
            .unwrap();
        *state.mcp_runtime.write().await = Some(runtime);

        let full_client = create_client(
            &state,
            CreateMcpClientInput {
                name: "E2E Full Agent".into(),
                scopes: all_known_scopes(),
            },
        )
        .await
        .unwrap();

        let readonly_client = create_client(
            &state,
            CreateMcpClientInput {
                name: "E2E ReadOnly Agent".into(),
                scopes: vec![crate::mcp::SCOPE_PROXY_READ.to_string()],
            },
        )
        .await
        .unwrap();

        let ep = endpoint(mcp_port);
        let client = crate::mcp::bridge::PostGateMcpClient::connect(
            "e2e-test-agent",
            Some(&ep),
            Some(&full_client.token),
        )
        .await
        .unwrap();

        // 1. Capabilities, tools, resources, templates, prompts
        let tools = client.list_tools().await.unwrap();
        assert!(tools.tools.len() >= 90);
        let resources = client.list_resources().await.unwrap();
        assert!(resources.resources.len() >= 11);
        let templates = client.list_resource_templates().await.unwrap();
        assert!(templates.resource_templates.len() >= 6);
        let prompts = client.list_prompts().await.unwrap();
        assert!(prompts.prompts.len() >= 4);
        let prompt = client
            .get_prompt("mock-api-endpoint", None)
            .await
            .unwrap();
        assert!(!prompt.messages.is_empty());

        // 2. System, Cert, Plugins, Debug status
        let caps = client
            .call_tool_json("postgate.system.capabilities", json!({}))
            .await
            .unwrap();
        assert_eq!(caps["headless"], json!(true));
        let cert = client
            .call_tool_json("postgate.cert.get", json!({}))
            .await
            .unwrap();
        assert!(cert["pem"].as_str().unwrap().contains("BEGIN CERTIFICATE"));

        // 3. Values CRUD
        client
            .call_tool_json(
                "postgate.values.save",
                json!({ "name": "agent_hdr", "content": "applied-by-mcp" }),
            )
            .await
            .unwrap();
        let val = client
            .call_tool_json("postgate.values.get", json!({ "name": "agent_hdr" }))
            .await
            .unwrap();
        assert_eq!(val["name"], json!("agent_hdr"));

        // 4. Rules dry-run explain + upsert
        let rule_line = format!(
            "http://127.0.0.1:{upstream_port}/echo reqHeaders://x-agent-rule={{agent_hdr}}"
        );
        let explained = client
            .call_tool_json(
                "postgate.rules.explain",
                json!({
                    "url": format!("http://127.0.0.1:{upstream_port}/echo"),
                    "method": "GET",
                    "candidateRules": rule_line,
                }),
            )
            .await
            .unwrap();
        assert_eq!(explained["matchedCount"], json!(1));
        assert_eq!(
            explained["requestHeadersAddedOrChanged"]["x-agent-rule"],
            json!("applied-by-mcp")
        );

        let group = client
            .call_tool_json(
                "postgate.rules.upsert_group",
                json!({
                    "name": "Agent E2E Rules",
                    "enabled": true,
                    "rawContent": rule_line,
                }),
            )
            .await
            .unwrap();
        let group_id = group["id"].as_str().unwrap().to_string();

        // 5. Start Proxy + Replay through Proxy + Capture Wait + Body + cURL + HAR
        let started = client
            .call_tool_json("postgate.proxy.start", json!({ "port": proxy_port }))
            .await
            .unwrap();
        assert_eq!(started["status"], json!("running"));

        let since = chrono::Utc::now().timestamp_millis() - 1000;
        let replay_res = client
            .call_tool_json(
                "postgate.replay.execute",
                json!({
                    "method": "GET",
                    "url": format!("http://127.0.0.1:{upstream_port}/echo"),
                    "throughProxy": true,
                }),
            )
            .await
            .unwrap();
        assert_eq!(replay_res["status"], json!(200));
        assert!(replay_res["body"]
            .as_str()
            .unwrap()
            .contains("applied-by-mcp"));

        let waited = client
            .call_tool_json(
                "postgate.capture.wait",
                json!({
                    "search": "/echo",
                    "since": since,
                    "timeoutMs": 5000,
                }),
            )
            .await
            .unwrap();
        assert_eq!(waited["matched"], json!(true));
        let capture_id = waited["item"]["id"].as_str().unwrap().to_string();

        let body = client
            .call_tool_json(
                "postgate.capture.get_body",
                json!({ "id": capture_id, "side": "response" }),
            )
            .await
            .unwrap();
        assert!(body["content"].as_str().unwrap().contains("applied-by-mcp"));

        let curl = client
            .call_tool_json("postgate.capture.to_curl", json!({ "id": capture_id }))
            .await
            .unwrap();
        assert!(curl["curl"].as_str().unwrap().contains("/echo"));

        // 6. Replay Collection & Saved Request CRUD
        let col = client
            .call_tool_json(
                "postgate.replay.create_collection",
                json!({ "name": "Agent Folder" }),
            )
            .await
            .unwrap();
        let col_id = col["id"].as_str().unwrap().to_string();
        let imported = client
            .call_tool_json(
                "postgate.replay.import_capture",
                json!({ "id": capture_id, "collectionId": col_id }),
            )
            .await
            .unwrap();
        let saved_id = imported["id"].as_str().unwrap().to_string();
        let exec_saved = client
            .call_tool_json(
                "postgate.replay.execute",
                json!({ "savedRequestId": saved_id, "throughProxy": true }),
            )
            .await
            .unwrap();
        assert_eq!(exec_saved["status"], json!(200));

        // 7. Read-only client must get 403 JSON-RPC error with missingScopes on restricted tool
        let http = reqwest::Client::new();
        let forbidden = http
            .post(&ep)
            .header("Authorization", format!("Bearer {}", readonly_client.token))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": {
                    "name": "postgate.rules.delete_group",
                    "arguments": { "id": group_id }
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(forbidden.status(), reqwest::StatusCode::FORBIDDEN);
        let err_json: serde_json::Value = forbidden.json().await.unwrap();
        assert_eq!(err_json["error"]["code"], json!(-32003));
        assert_eq!(
            err_json["error"]["data"]["missingScopes"],
            json!([crate::mcp::SCOPE_RULES_WRITE])
        );

        // Cleanup
        client
            .call_tool_json("postgate.proxy.stop", json!({}))
            .await
            .unwrap();
        client.close().await;
        stop_server(Arc::clone(&state), false).await.unwrap();
        upstream_task.abort();
    }
}
