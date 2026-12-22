use super::{PostGateApi, RuntimeCapabilitiesView};
use crate::error::{PostGateError, Result};
use crate::mcp::auth::validate_scopes;
use crate::mcp::discovery::{remove_session_file, AUTO_DISCOVERY_CLIENT_NAME};
use crate::mcp::manager;
use crate::mcp::{
    CreateMcpClientInput, CreatedMcpClient, McpAuditEvent, McpClient, McpClientConfig, McpStatus,
};
use tauri::Manager;

pub(crate) const MCP_CHANGED_EVENT: &str = "mcp:changed";

impl PostGateApi {
    pub fn runtime_capabilities(&self) -> RuntimeCapabilitiesView {
        #[cfg(target_os = "macos")]
        let cloudkit_sync = crate::cloudkit_sync::is_available();
        #[cfg(not(target_os = "macos"))]
        let cloudkit_sync = false;

        RuntimeCapabilitiesView {
            version: env!("CARGO_PKG_VERSION").to_string(),
            quic: cfg!(feature = "quic"),
            cloudkit_sync,
            icloud_sync: cfg!(target_os = "macos"),
            data_dir: self.state.data_dir.to_string_lossy().to_string(),
            plugins_dir: self.state.plugins_dir.to_string_lossy().to_string(),
            ca_cert_path: self
                .state
                .data_dir
                .join("ca.crt")
                .to_string_lossy()
                .to_string(),
            headless: self.state.app_handle.is_none(),
        }
    }

    pub fn show_main_window(&self) -> Result<bool> {
        let Some(ref app_handle) = self.state.app_handle else {
            return Ok(false);
        };
        let window = app_handle
            .get_webview_window("main")
            .ok_or_else(|| PostGateError::NotFound("Main window not found".into()))?;
        window
            .show()
            .map_err(|e| PostGateError::InvalidState(e.to_string()))?;
        window
            .set_focus()
            .map_err(|e| PostGateError::InvalidState(e.to_string()))?;
        Ok(true)
    }

    pub async fn mcp_status(&self) -> Result<McpStatus> {
        manager::status(&self.state, None).await
    }

    pub async fn list_mcp_clients(&self) -> Result<Vec<McpClient>> {
        let db = self.state.get_database().await?;
        db.get_mcp_clients().await
    }

    pub async fn create_mcp_client(&self, input: CreateMcpClientInput) -> Result<CreatedMcpClient> {
        let created = manager::create_client(&self.state, input).await?;
        self.state.emit_ui(MCP_CHANGED_EVENT, ());
        Ok(created)
    }

    pub async fn revoke_mcp_client(&self, id: &str) -> Result<bool> {
        let db = self.state.get_database().await?;
        let revoked = db.revoke_mcp_client(id).await?;
        if revoked {
            let auto_discovery = db
                .get_mcp_client(id)
                .await?
                .is_some_and(|client| client.name == AUTO_DISCOVERY_CLIENT_NAME);
            // Its token no longer works, so stop advertising it to local agents.
            if auto_discovery && self.state.mcp_runtime.read().await.is_some() {
                remove_session_file(false);
            }
            self.state.emit_ui(MCP_CHANGED_EVENT, ());
        }
        Ok(revoked)
    }

    pub async fn rotate_mcp_client_token(&self, id: &str) -> Result<CreatedMcpClient> {
        let rotated = manager::rotate_client_token(&self.state, id)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("MCP client '{}' not found", id)))?;
        self.state.emit_ui(MCP_CHANGED_EVENT, ());
        Ok(rotated)
    }

    pub async fn set_mcp_client_scopes(&self, id: &str, scopes: Vec<String>) -> Result<bool> {
        let scopes = validate_scopes(scopes)?;
        let db = self.state.get_database().await?;
        let updated = db.update_mcp_client_scopes(id, &scopes).await?;
        if updated {
            self.state.emit_ui(MCP_CHANGED_EVENT, ());
        }
        Ok(updated)
    }

    pub async fn get_mcp_client_config(&self) -> Result<McpClientConfig> {
        manager::client_config(&self.state).await
    }

    pub async fn list_mcp_audit_events(&self, limit: Option<i32>) -> Result<Vec<McpAuditEvent>> {
        let db = self.state.get_database().await?;
        db.list_mcp_audit_events(limit.unwrap_or(100)).await
    }
}
