use crate::api::PostGateApi;
use crate::error::Result;
use crate::state::AppState;
use serde::Serialize;
use std::sync::Arc;
use tauri::State;

#[derive(Debug, Serialize)]
pub struct CertificateInfo {
    pub installed: bool,
    pub pem: String,
}

/// Get the CA certificate
#[tauri::command]
pub async fn get_ca_certificate(state: State<'_, Arc<AppState>>) -> Result<CertificateInfo> {
    let detail = PostGateApi::new(Arc::clone(&state)).get_ca_certificate()?;
    Ok(CertificateInfo {
        installed: detail.installed,
        pem: detail.pem,
    })
}

/// Install the CA certificate to the system
#[tauri::command]
pub async fn install_ca_certificate(state: State<'_, Arc<AppState>>) -> Result<bool> {
    PostGateApi::new(Arc::clone(&state)).install_ca_certificate()
}

/// Export the CA certificate to a file
#[tauri::command]
pub async fn export_ca_certificate(path: String, state: State<'_, Arc<AppState>>) -> Result<bool> {
    PostGateApi::new(Arc::clone(&state)).export_ca_certificate(&path)
}
