use crate::api::PostGateApi;
use crate::error::Result;
use crate::proxy::{
    decompress_body_bounded, ProxyConfig, ProxyStatus, MAX_DECOMPRESSED_BODY_SIZE,
};
use crate::state::{redact_headers, AppState};
use crate::storage::{PaginatedResult, StoredCapturedRequest};
use bytes::Bytes;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use tauri::State;

#[derive(Debug, Serialize)]
pub struct ProxyStatusResponse {
    pub status: ProxyStatus,
    pub port: u16,
    pub error: Option<String>,
}

/// Start the proxy server
#[tauri::command]
pub async fn start_proxy(
    config: ProxyConfig,
    state: State<'_, Arc<AppState>>,
) -> Result<ProxyStatusResponse> {
    tracing::info!("Starting proxy with config: {:?}", config);
    let view = PostGateApi::new(Arc::clone(&state))
        .start_proxy(config)
        .await?;
    Ok(ProxyStatusResponse {
        status: view.status,
        port: view.port,
        error: view.error,
    })
}

/// Stop the proxy server
#[tauri::command]
pub async fn stop_proxy(state: State<'_, Arc<AppState>>) -> Result<ProxyStatusResponse> {
    tracing::info!("Stopping proxy");
    let view = PostGateApi::new(Arc::clone(&state)).stop_proxy().await?;
    Ok(ProxyStatusResponse {
        status: view.status,
        port: view.port,
        error: view.error,
    })
}

/// Get the current proxy status
#[tauri::command]
pub async fn get_proxy_status(state: State<'_, Arc<AppState>>) -> Result<ProxyStatusResponse> {
    let view = PostGateApi::new(Arc::clone(&state)).proxy_status().await?;
    Ok(ProxyStatusResponse {
        status: view.status,
        port: view.port,
        error: view.error,
    })
}

async fn lookup_content_encoding(
    state: &AppState,
    id: &str,
    is_request: bool,
) -> Option<String> {
    let find_ce = |hdrs: &HashMap<String, String>| {
        hdrs.iter()
            .find_map(|(k, v)| k.eq_ignore_ascii_case("content-encoding").then(|| v.clone()))
    };
    if let Some(meta) = state.capture_index.get(id) {
        let hdrs = if is_request {
            meta.request_headers.as_ref()
        } else {
            meta.response_headers.as_ref()
        };
        if let Some(ce) = hdrs.and_then(find_ce) {
            return Some(ce);
        }
    }
    if let Ok(storage) = state.get_captured_storage().await {
        if let Ok(Some(stored)) = storage.get_request(id).await {
            let hdrs = if is_request {
                stored.request_headers.as_ref()
            } else {
                stored.response_headers.as_ref()
            };
            if let Some(ce) = hdrs.and_then(find_ce) {
                return Some(ce);
            }
        }
    }
    None
}

async fn maybe_decode_capture_body(
    state: &AppState,
    id: &str,
    bytes: &Bytes,
    is_request: bool,
) -> Vec<u8> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let ce = lookup_content_encoding(state, id, is_request).await;
    decompress_body_bounded(bytes, ce.as_deref(), MAX_DECOMPRESSED_BODY_SIZE)
        .map(|b| b.to_vec())
        .unwrap_or_else(|| bytes.to_vec())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnredactedCaptureHeaders {
    pub request_headers: Option<HashMap<String, String>>,
    pub response_headers: Option<HashMap<String, String>>,
}

/// Retrieve unredacted live headers for an in-memory capture when the user
/// explicitly reveals sensitive values, inspects Cookies, or copies as cURL/fetch.
#[tauri::command]
pub async fn get_capture_unredacted_headers(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<UnredactedCaptureHeaders>> {
    Ok(state
        .capture_index
        .get(&id)
        .map(|meta| UnredactedCaptureHeaders {
            request_headers: meta.request_headers,
            response_headers: meta.response_headers,
        }))
}

/// Get request body by ID
#[tauri::command]
pub async fn get_request_body(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<Vec<u8>>> {
    if let Some(body) = state.body_storage.get_request_body(&id).await {
        return Ok(Some(
            maybe_decode_capture_body(&state, &id, &body.data, true).await,
        ));
    }
    if let Some(meta) = state.capture_index.get(&id) {
        if meta.request_size == 0 && (meta.response_status.is_some() || meta.error.is_some()) {
            return Ok(Some(Vec::new()));
        }
    }
    Ok(None)
}

/// Get response body by ID
#[tauri::command]
pub async fn get_response_body(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<Vec<u8>>> {
    if let Some(body) = state.body_storage.get_response_body(&id).await {
        return Ok(Some(
            maybe_decode_capture_body(&state, &id, &body.data, false).await,
        ));
    }
    if let Some(meta) = state.capture_index.get(&id) {
        if meta.response_size == Some(0) {
            return Ok(Some(Vec::new()));
        }
    }
    Ok(None)
}

/// Clear all captured data in memory
#[tauri::command]
pub async fn clear_captured_data(state: State<'_, Arc<AppState>>) -> Result<()> {
    PostGateApi::new(Arc::clone(&state))
        .clear_capture_memory()
        .await;
    Ok(())
}

/// Load captured history (paginated)
#[tauri::command]
pub async fn load_captured_history(
    page: i32,
    page_size: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<PaginatedResult<StoredCapturedRequest>> {
    let storage = state.get_captured_storage().await?;
    let mut result = storage.get_requests_paginated(page, page_size).await?;
    for item in &mut result.items {
        if let Some(headers) = &mut item.request_headers {
            redact_headers(headers);
        }
        if let Some(headers) = &mut item.response_headers {
            redact_headers(headers);
        }
    }
    Ok(result)
}

/// Get persisted request body
#[tauri::command]
pub async fn get_persisted_request_body(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<Vec<u8>>> {
    let storage = state.get_captured_storage().await?;
    let Some(body) = storage.get_body(&id, true).await? else {
        return Ok(None);
    };
    Ok(Some(
        maybe_decode_capture_body(&state, &id, &body, true).await,
    ))
}

/// Get persisted response body
#[tauri::command]
pub async fn get_persisted_response_body(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<Vec<u8>>> {
    let storage = state.get_captured_storage().await?;
    let Some(body) = storage.get_body(&id, false).await? else {
        return Ok(None);
    };
    Ok(Some(
        maybe_decode_capture_body(&state, &id, &body, false).await,
    ))
}

/// Clear all captured history (both memory and persistent)
#[tauri::command]
pub async fn clear_captured_history(state: State<'_, Arc<AppState>>) -> Result<()> {
    PostGateApi::new(Arc::clone(&state))
        .clear_capture_history()
        .await
}

/// Clear captured history before specified timestamp
#[tauri::command]
pub async fn clear_captured_history_before(
    before_timestamp: i64,
    state: State<'_, Arc<AppState>>,
) -> Result<u64> {
    PostGateApi::new(Arc::clone(&state))
        .clear_capture_history_before(before_timestamp)
        .await
}

/// Set persistence enabled/disabled
#[tauri::command]
pub async fn set_persistence_enabled(enabled: bool, state: State<'_, Arc<AppState>>) -> Result<()> {
    PostGateApi::new(Arc::clone(&state)).set_persistence_enabled(enabled);
    Ok(())
}

/// Get persistence enabled status
#[tauri::command]
pub async fn get_persistence_enabled(state: State<'_, Arc<AppState>>) -> Result<bool> {
    Ok(PostGateApi::new(Arc::clone(&state)).get_persistence_enabled())
}

/// Get captured history count
#[tauri::command]
pub async fn get_captured_history_count(state: State<'_, Arc<AppState>>) -> Result<i64> {
    PostGateApi::new(Arc::clone(&state))
        .get_captured_history_count()
        .await
}

/// Get all local network addresses for proxy configuration
#[tauri::command]
pub async fn get_local_ip(state: State<'_, Arc<AppState>>) -> Result<Vec<NetworkAddress>> {
    Ok(PostGateApi::new(Arc::clone(&state))
        .get_local_ips()
        .into_iter()
        .map(|addr| NetworkAddress {
            ip: addr.ip,
            name: addr.name,
            is_default: addr.is_default,
        })
        .collect())
}

#[derive(Debug, Serialize, Clone)]
pub struct NetworkAddress {
    pub ip: String,
    pub name: String,
    pub is_default: bool,
}
