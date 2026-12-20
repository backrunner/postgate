use crate::api::PostGateApi;
use crate::error::Result;
use crate::mcp::manager;
use crate::mcp::{
    CreateMcpClientInput, CreatedMcpClient, McpAuditEvent, McpClient, McpClientConfig, McpStatus,
};
use crate::state::AppState;
use serde::Deserialize;
use std::sync::Arc;
use tauri::State;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartMcpServerInput {
    pub port: Option<u16>,
    pub allowed_origins: Option<Vec<String>>,
}

#[tauri::command]
pub async fn get_mcp_status(state: State<'_, Arc<AppState>>) -> Result<McpStatus> {
    PostGateApi::new(Arc::clone(&state)).mcp_status().await
}

#[tauri::command]
pub async fn start_mcp_server(
    input: Option<StartMcpServerInput>,
    state: State<'_, Arc<AppState>>,
) -> Result<McpStatus> {
    let input = input.unwrap_or(StartMcpServerInput {
        port: None,
        allowed_origins: None,
    });
    let status =
        manager::start_server(Arc::clone(&state), input.port, input.allowed_origins).await?;
    state.emit_ui("mcp:changed", ());
    Ok(status)
}

#[tauri::command]
pub async fn stop_mcp_server(state: State<'_, Arc<AppState>>) -> Result<McpStatus> {
    let status = manager::stop_server(Arc::clone(&state), true).await?;
    state.emit_ui("mcp:changed", ());
    Ok(status)
}

#[tauri::command]
pub async fn create_mcp_client(
    input: CreateMcpClientInput,
    state: State<'_, Arc<AppState>>,
) -> Result<CreatedMcpClient> {
    PostGateApi::new(Arc::clone(&state))
        .create_mcp_client(input)
        .await
}

#[tauri::command]
pub async fn list_mcp_clients(state: State<'_, Arc<AppState>>) -> Result<Vec<McpClient>> {
    PostGateApi::new(Arc::clone(&state))
        .list_mcp_clients()
        .await
}

#[tauri::command]
pub async fn revoke_mcp_client(id: String, state: State<'_, Arc<AppState>>) -> Result<bool> {
    PostGateApi::new(Arc::clone(&state))
        .revoke_mcp_client(&id)
        .await
}

#[tauri::command]
pub async fn rotate_mcp_client_token(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<CreatedMcpClient> {
    PostGateApi::new(Arc::clone(&state))
        .rotate_mcp_client_token(&id)
        .await
}

#[tauri::command]
pub async fn set_mcp_client_scopes(
    id: String,
    scopes: Vec<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<bool> {
    PostGateApi::new(Arc::clone(&state))
        .set_mcp_client_scopes(&id, scopes)
        .await
}

#[tauri::command]
pub async fn get_mcp_client_config(state: State<'_, Arc<AppState>>) -> Result<McpClientConfig> {
    PostGateApi::new(Arc::clone(&state))
        .get_mcp_client_config()
        .await
}

#[tauri::command]
pub async fn list_mcp_audit_events(
    limit: Option<i32>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<McpAuditEvent>> {
    PostGateApi::new(Arc::clone(&state))
        .list_mcp_audit_events(limit)
        .await
}
