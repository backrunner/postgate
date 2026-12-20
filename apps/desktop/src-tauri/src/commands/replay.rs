//! Replay Tauri commands

use crate::api::PostGateApi;
use crate::error::Result;
use crate::replay::{
    Collection, CollectionTree, KeyValuePair, ReplayResponse, RequestBody, RequestHistory,
    SavedRequest,
};
use crate::state::AppState;
use base64::{engine::general_purpose, Engine as _};
use std::collections::HashMap;
use std::sync::Arc;
use tauri::State;
use uuid::Uuid;

/// Get all collections as a tree structure
#[tauri::command]
pub async fn get_collection_tree(state: State<'_, Arc<AppState>>) -> Result<CollectionTree> {
    PostGateApi::new(Arc::clone(&state))
        .get_collection_tree()
        .await
}

/// Get all collections (flat list)
#[tauri::command]
pub async fn get_collections(state: State<'_, Arc<AppState>>) -> Result<Vec<Collection>> {
    PostGateApi::new(Arc::clone(&state)).get_collections().await
}

/// Create a new collection
#[tauri::command]
pub async fn create_collection(
    state: State<'_, Arc<AppState>>,
    name: String,
    parent_id: Option<String>,
) -> Result<Collection> {
    PostGateApi::new(Arc::clone(&state))
        .create_collection(name, parent_id)
        .await
}

/// Update a collection
#[tauri::command]
pub async fn update_collection(
    state: State<'_, Arc<AppState>>,
    id: String,
    name: Option<String>,
    parent_id: Option<Option<String>>,
) -> Result<Collection> {
    PostGateApi::new(Arc::clone(&state))
        .update_collection(&id, name, parent_id)
        .await
}

/// Delete a collection and its contents
#[tauri::command]
pub async fn delete_collection(
    state: State<'_, Arc<AppState>>,
    id: String,
    delete_contents: bool,
) -> Result<()> {
    PostGateApi::new(Arc::clone(&state))
        .delete_collection(&id, delete_contents)
        .await
}

/// Get all saved requests (optionally filtered by collection)
#[tauri::command]
pub async fn get_saved_requests(
    state: State<'_, Arc<AppState>>,
    collection_id: Option<String>,
) -> Result<Vec<SavedRequest>> {
    PostGateApi::new(Arc::clone(&state))
        .get_saved_requests(collection_id.as_deref())
        .await
}

/// Get a single saved request
#[tauri::command]
pub async fn get_saved_request(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<Option<SavedRequest>> {
    PostGateApi::new(Arc::clone(&state))
        .get_saved_request(&id)
        .await
}

/// Create a new saved request
#[tauri::command]
pub async fn create_saved_request(
    state: State<'_, Arc<AppState>>,
    request: SavedRequest,
) -> Result<SavedRequest> {
    PostGateApi::new(Arc::clone(&state))
        .create_saved_request(request)
        .await
}

/// Update a saved request
#[tauri::command]
pub async fn update_saved_request(
    state: State<'_, Arc<AppState>>,
    request: SavedRequest,
) -> Result<SavedRequest> {
    PostGateApi::new(Arc::clone(&state))
        .update_saved_request(request)
        .await
}

/// Delete a saved request
#[tauri::command]
pub async fn delete_saved_request(state: State<'_, Arc<AppState>>, id: String) -> Result<()> {
    PostGateApi::new(Arc::clone(&state))
        .delete_saved_request(&id)
        .await
}

/// Move a request to a different collection
#[tauri::command]
pub async fn move_request(
    state: State<'_, Arc<AppState>>,
    request_id: String,
    collection_id: Option<String>,
) -> Result<()> {
    PostGateApi::new(Arc::clone(&state))
        .move_request(&request_id, collection_id.as_deref())
        .await
}

/// Duplicate a saved request
#[tauri::command]
pub async fn duplicate_request(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<SavedRequest> {
    PostGateApi::new(Arc::clone(&state))
        .duplicate_request(&id)
        .await
}

/// Execute a request and return the response
#[tauri::command]
pub async fn execute_saved_request(
    state: State<'_, Arc<AppState>>,
    request: SavedRequest,
) -> Result<ReplayResponse> {
    PostGateApi::new(Arc::clone(&state))
        .execute_replay(request)
        .await
}

/// Get request history
#[tauri::command]
pub async fn get_request_history(
    state: State<'_, Arc<AppState>>,
    limit: Option<i32>,
) -> Result<Vec<RequestHistory>> {
    PostGateApi::new(Arc::clone(&state))
        .get_request_history(limit)
        .await
}

/// Clear request history
#[tauri::command]
pub async fn clear_request_history(state: State<'_, Arc<AppState>>) -> Result<()> {
    PostGateApi::new(Arc::clone(&state))
        .clear_request_history()
        .await
}

/// Import request data from capture
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ImportCaptureInput {
    pub id: Option<String>,
    pub method: String,
    pub url: String,
    pub path: String,
    pub request_headers: Option<HashMap<String, String>>,
}

/// Import a request from captured data
#[tauri::command]
pub async fn import_from_capture(
    state: State<'_, Arc<AppState>>,
    captured_request: ImportCaptureInput,
    collection_id: Option<String>,
) -> Result<SavedRequest> {
    let now = chrono::Utc::now().timestamp_millis();

    let mut request_headers = captured_request.request_headers.unwrap_or_default();
    // Restore real unredacted `Authorization` / `Cookie` values from the in-memory
    // `capture_index` when available so "Send to Replay" doesn't send `[redacted]`.
    if let Some(ref cid) = captured_request.id {
        if let Some(live) = state.capture_index.get(cid) {
            if let Some(unredacted) = live.request_headers {
                for (uk, uv) in unredacted {
                    if let Some((_, existing_val)) = request_headers
                        .iter_mut()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&uk))
                    {
                        if existing_val == "[redacted]" {
                            *existing_val = uv;
                        }
                    } else {
                        request_headers.insert(uk, uv);
                    }
                }
            }
        }
    }
    let content_type = header_value(&request_headers, "content-type").map(str::to_string);
    let body_bytes = load_captured_request_body(&state, captured_request.id.as_deref()).await?;
    let body = request_body_from_capture(body_bytes.as_deref(), content_type.as_deref());

    // Convert headers to KeyValuePairs
    let headers = request_headers
        .into_iter()
        .map(|(key, value)| KeyValuePair {
            key,
            value,
            enabled: true,
            description: None,
        })
        .collect();

    // Parse query params from URL
    let url_obj = url::Url::parse(&captured_request.url).ok();
    let query_params = url_obj
        .as_ref()
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| KeyValuePair {
                    key: k.to_string(),
                    value: v.to_string(),
                    enabled: true,
                    description: None,
                })
                .collect()
        })
        .unwrap_or_default();

    // Get base URL without query string
    let base_url = url_obj
        .map(|mut u| {
            u.set_query(None);
            u.to_string()
        })
        .unwrap_or(captured_request.url.clone());

    let request = SavedRequest {
        id: Uuid::new_v4().to_string(),
        name: format!("{} {}", captured_request.method, captured_request.path),
        collection_id,
        method: captured_request.method,
        url: base_url,
        headers,
        query_params,
        body,
        created_at: now,
        updated_at: now,
    };

    let db = state.get_database().await?;
    db.save_request(&request).await?;

    Ok(request)
}

async fn load_captured_request_body(
    state: &State<'_, Arc<AppState>>,
    capture_id: Option<&str>,
) -> Result<Option<Vec<u8>>> {
    let Some(capture_id) = capture_id else {
        return Ok(None);
    };

    if let Some(body) = state.body_storage.get_request_body(capture_id).await {
        return Ok(Some(body.data.to_vec()));
    }

    if let Some(meta) = state.capture_index.get(capture_id) {
        if meta.request_size == 0 && (meta.response_status.is_some() || meta.error.is_some()) {
            return Ok(Some(Vec::new()));
        }
    }

    let storage = state.get_captured_storage().await?;
    storage
        .get_body(capture_id, true)
        .await
        .map(|body| body.map(|bytes| bytes.to_vec()))
}

fn request_body_from_capture(body: Option<&[u8]>, content_type: Option<&str>) -> RequestBody {
    let Some(body) = body else {
        return RequestBody::None;
    };
    if body.is_empty() {
        return RequestBody::None;
    }

    let content_type = content_type.unwrap_or("application/octet-stream");
    if looks_textual_content_type(content_type) {
        if let Ok(content) = std::str::from_utf8(body) {
            return RequestBody::Raw {
                content: content.to_string(),
                content_type: content_type.to_string(),
            };
        }
    }

    RequestBody::Binary {
        file_name: None,
        data: Some(general_purpose::STANDARD.encode(body)),
    }
}

fn looks_textual_content_type(content_type: &str) -> bool {
    let content_type = content_type.to_ascii_lowercase();
    content_type.starts_with("text/")
        || content_type.contains("json")
        || content_type.contains("xml")
        || content_type.contains("javascript")
        || content_type.contains("ecmascript")
        || content_type.contains("x-www-form-urlencoded")
        || content_type.contains("graphql")
}

fn header_value<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value.as_str()))
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn request_body_from_capture_preserves_text_body_as_raw() {
        let body = request_body_from_capture(
            Some(br#"{"ok":true}"#),
            Some("application/json; charset=utf-8"),
        );

        match body {
            RequestBody::Raw {
                content,
                content_type,
            } => {
                assert_eq!(content, r#"{"ok":true}"#);
                assert_eq!(content_type, "application/json; charset=utf-8");
            }
            other => panic!("expected raw body, got {other:?}"),
        }
    }

    #[test]
    fn request_body_from_capture_uses_binary_for_non_text_body() {
        let bytes = [0, 255, 16];
        let body = request_body_from_capture(Some(&bytes), Some("application/octet-stream"));

        match body {
            RequestBody::Binary { file_name, data } => {
                assert!(file_name.is_none());
                assert_eq!(data.as_deref(), Some("AP8Q"));
            }
            other => panic!("expected binary body, got {other:?}"),
        }
    }

    #[test]
    fn header_value_matches_case_insensitively() {
        let headers = HashMap::from([("Content-Type".to_string(), "text/plain".to_string())]);

        assert_eq!(header_value(&headers, "content-type"), Some("text/plain"));
    }
}
