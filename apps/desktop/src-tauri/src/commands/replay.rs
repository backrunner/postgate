//! Replay Tauri commands

use crate::api::PostGateApi;
use crate::error::{PostGateError, Result};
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

/// Largest body the proxy captures (`proxy::body::MAX_BODY_SIZE`).
const MAX_CAPTURED_BODY_SIZE: usize = 10 * 1024 * 1024;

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
    import_from_capture_core(&state, captured_request, collection_id).await
}

pub(crate) async fn import_from_capture_core(
    state: &Arc<AppState>,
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
                        if existing_val == REDACTED_HEADER_VALUE {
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
    let body_bytes = load_captured_request_body(state, captured_request.id.as_deref()).await?;
    // The body is kept exactly as captured (possibly compressed), so it stays
    // consistent with the captured `Content-Encoding` header.
    let body = request_body_from_capture(body_bytes.as_deref(), content_type.as_deref());

    let request = SavedRequest {
        id: Uuid::new_v4().to_string(),
        name: format!("{} {}", captured_request.method, captured_request.path),
        collection_id,
        method: captured_request.method,
        // Keep the raw query in the URL: splitting it into params and encoding
        // it again changes bytes (`?inline`, `%20`), which breaks signed URLs.
        url: captured_request.url,
        headers: headers_from_capture(request_headers),
        query_params: Vec::new(),
        body,
        created_at: now,
        updated_at: now,
    };

    let db = state.get_database().await?;
    db.save_request(&request).await?;

    Ok(request)
}

/// Placeholder that replaces sensitive header values in persisted captures.
const REDACTED_HEADER_VALUE: &str = "[redacted]";

fn headers_from_capture(headers: HashMap<String, String>) -> Vec<KeyValuePair> {
    headers
        .into_iter()
        .map(|(key, value)| {
            // The real value is gone. Keep the header visible but disabled
            // rather than sending the placeholder to the server.
            let redacted = value == REDACTED_HEADER_VALUE;
            KeyValuePair {
                key,
                value,
                enabled: !redacted,
                description: redacted.then(|| {
                    "Not stored in capture history; enter the value and enable it".to_string()
                }),
            }
        })
        .collect()
}

async fn load_captured_request_body(
    state: &Arc<AppState>,
    capture_id: Option<&str>,
) -> Result<Option<Vec<u8>>> {
    let Some(capture_id) = capture_id else {
        return Ok(None);
    };
    let truncated = || {
        PostGateError::InvalidState(
            "The request body exceeded the capture limit and was not stored completely, so it cannot be replayed"
                .into(),
        )
    };

    if let Some(body) = state.body_storage.get_request_body(capture_id).await {
        if body.truncated {
            return Err(truncated());
        }
        return Ok(Some(body.data.to_vec()));
    }

    let live = state.capture_index.get(capture_id);
    if let Some(meta) = &live {
        if meta.request_size == 0 && (meta.response_status.is_some() || meta.error.is_some()) {
            return Ok(Some(Vec::new()));
        }
    }

    let storage = state.get_captured_storage().await?;
    let Some(body) = storage.get_body(capture_id, true).await? else {
        return Ok(None);
    };
    if body.len() >= MAX_CAPTURED_BODY_SIZE {
        let original_size = match live {
            Some(meta) => Some(meta.request_size),
            None => storage
                .get_request(capture_id)
                .await?
                .map(|stored| stored.request_size),
        };
        if original_size.is_some_and(|size| size as usize > body.len()) {
            return Err(truncated());
        }
    }
    Ok(Some(body.to_vec()))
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

    fn capture(id: &str, url: &str, headers: &[(&str, &str)]) -> ImportCaptureInput {
        ImportCaptureInput {
            id: Some(id.into()),
            method: "POST".into(),
            url: url.into(),
            path: "/x".into(),
            request_headers: Some(
                headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            ),
        }
    }

    #[tokio::test]
    async fn import_keeps_raw_query_and_compressed_body_and_disables_redacted_headers() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());
        let gzip = [0x1f, 0x8b, 0x08, 0x00, 0xff];
        state.body_storage.store_request_body_sync(
            "gz",
            crate::proxy::CapturedBody::new(bytes::Bytes::copy_from_slice(&gzip), false),
        );

        let url = "https://example.com/x?inline&sig=a%20b,c";
        let request = import_from_capture_core(
            &state,
            capture(
                "gz",
                url,
                &[
                    ("content-type", "application/json"),
                    ("content-encoding", "gzip"),
                    ("authorization", "[redacted]"),
                ],
            ),
            None,
        )
        .await
        .unwrap();

        assert_eq!(request.url, url);
        assert!(request.query_params.is_empty());
        match request.body {
            RequestBody::Binary { data, .. } => {
                assert_eq!(data, Some(general_purpose::STANDARD.encode(gzip)));
            }
            other => panic!("expected raw compressed bytes, got {other:?}"),
        }
        for header in &request.headers {
            assert_eq!(header.enabled, header.key != "authorization", "{}", header.key);
        }
    }

    #[tokio::test]
    async fn import_rejects_truncated_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());
        state.body_storage.store_request_body_sync(
            "big",
            crate::proxy::CapturedBody::new(bytes::Bytes::from_static(b"partial"), true),
        );
        assert!(import_from_capture_core(
            &state,
            capture("big", "https://example.com/x", &[]),
            None
        )
        .await
        .is_err());
    }

    #[test]
    fn header_value_matches_case_insensitively() {
        let headers = HashMap::from([("Content-Type".to_string(), "text/plain".to_string())]);

        assert_eq!(header_value(&headers, "content-type"), Some("text/plain"));
    }
}
