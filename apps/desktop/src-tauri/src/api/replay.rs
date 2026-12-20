use super::{
    CaptureBodyEncoding, CaptureBodyInput, CaptureBodySide, CaptureBodySource, PostGateApi,
};
use crate::error::{PostGateError, Result};
use crate::proxy::ProxyStatus;
use crate::replay::{
    self, Collection, CollectionNode, CollectionTree, KeyValuePair, ReplayResponse, RequestBody,
    RequestHistory, SavedRequest,
};
use std::collections::HashMap;
use uuid::Uuid;

pub(crate) const REPLAY_CHANGED_EVENT: &str = "replay:changed";

impl PostGateApi {
    pub async fn get_collection_tree(&self) -> Result<CollectionTree> {
        let db = self.state.get_database().await?;
        let collections = db.get_collections().await?;
        let requests = db.get_saved_requests().await?;
        Ok(build_collection_tree(collections, requests))
    }

    pub async fn get_collections(&self) -> Result<Vec<Collection>> {
        let db = self.state.get_database().await?;
        db.get_collections().await
    }

    pub async fn create_collection(
        &self,
        name: String,
        parent_id: Option<String>,
    ) -> Result<Collection> {
        let db = self.state.get_database().await?;
        if let Some(ref pid) = parent_id {
            if db.get_collection(pid).await?.is_none() {
                return Err(PostGateError::NotFound(format!(
                    "Parent collection '{}' not found",
                    pid
                )));
            }
        }
        let now = chrono::Utc::now().timestamp_millis();
        let collection = Collection {
            id: Uuid::new_v4().to_string(),
            name,
            parent_id,
            created_at: now,
            updated_at: now,
        };
        db.save_collection(&collection).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(collection)
    }

    pub async fn update_collection(
        &self,
        id: &str,
        name: Option<String>,
        parent_id: Option<Option<String>>,
    ) -> Result<Collection> {
        let db = self.state.get_database().await?;
        let mut collection = db
            .get_collection(id)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("Collection '{}' not found", id)))?;
        if let Some(name) = name {
            collection.name = name;
        }
        if let Some(parent_id) = parent_id {
            if let Some(ref pid) = parent_id {
                if pid == id {
                    return Err(PostGateError::InvalidState(
                        "A collection cannot be its own parent".into(),
                    ));
                }
                let all = db.get_collections().await?;
                let parent_map: HashMap<&str, Option<&str>> = all
                    .iter()
                    .map(|c| (c.id.as_str(), c.parent_id.as_deref()))
                    .collect();
                if !parent_map.contains_key(pid.as_str()) {
                    return Err(PostGateError::NotFound(format!(
                        "Parent collection '{}' not found",
                        pid
                    )));
                }
                let mut seen = std::collections::HashSet::new();
                seen.insert(id);
                let mut cursor: Option<&str> = Some(pid.as_str());
                while let Some(curr) = cursor {
                    if !seen.insert(curr) {
                        return Err(PostGateError::InvalidState(
                            "Cannot move collection into one of its own descendants".into(),
                        ));
                    }
                    cursor = parent_map.get(curr).copied().flatten();
                }
            }
            collection.parent_id = parent_id;
        }
        collection.updated_at = chrono::Utc::now().timestamp_millis();
        db.save_collection(&collection).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(collection)
    }

    pub async fn delete_collection(&self, id: &str, delete_contents: bool) -> Result<()> {
        let db = self.state.get_database().await?;
        if delete_contents {
            db.delete_requests_in_collection(id).await?;
            db.delete_collection_recursive(id).await?;
        } else {
            db.move_collection_contents_to_root(id).await?;
        }
        db.delete_collection(id).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(())
    }

    pub async fn get_saved_requests(
        &self,
        collection_id: Option<&str>,
    ) -> Result<Vec<SavedRequest>> {
        let db = self.state.get_database().await?;
        if let Some(collection_id) = collection_id {
            db.get_requests_in_collection(collection_id).await
        } else {
            db.get_saved_requests().await
        }
    }

    pub async fn get_saved_request(&self, id: &str) -> Result<Option<SavedRequest>> {
        let db = self.state.get_database().await?;
        db.get_saved_request(id).await
    }

    pub async fn create_saved_request(&self, mut request: SavedRequest) -> Result<SavedRequest> {
        let db = self.state.get_database().await?;
        let now = chrono::Utc::now().timestamp_millis();
        request.id = Uuid::new_v4().to_string();
        request.created_at = now;
        request.updated_at = now;
        db.save_request(&request).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(request)
    }

    pub async fn update_saved_request(&self, mut request: SavedRequest) -> Result<SavedRequest> {
        let db = self.state.get_database().await?;
        request.updated_at = chrono::Utc::now().timestamp_millis();
        db.save_request(&request).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(request)
    }

    pub async fn delete_saved_request(&self, id: &str) -> Result<()> {
        let db = self.state.get_database().await?;
        db.delete_request(id).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(())
    }

    pub async fn move_request(
        &self,
        request_id: &str,
        collection_id: Option<&str>,
    ) -> Result<()> {
        let db = self.state.get_database().await?;
        db.move_request(request_id, collection_id).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(())
    }

    pub async fn duplicate_request(&self, id: &str) -> Result<SavedRequest> {
        let db = self.state.get_database().await?;
        let original = db
            .get_saved_request(id)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("Saved request '{}' not found", id)))?;
        let now = chrono::Utc::now().timestamp_millis();
        let duplicate = SavedRequest {
            id: Uuid::new_v4().to_string(),
            name: format!("{} (copy)", original.name),
            created_at: now,
            updated_at: now,
            ..original
        };
        db.save_request(&duplicate).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(duplicate)
    }

    pub async fn execute_replay(&self, request: SavedRequest) -> Result<ReplayResponse> {
        self.execute_replay_with_options(request, false).await
    }

    pub async fn execute_replay_with_options(
        &self,
        request: SavedRequest,
        through_proxy: bool,
    ) -> Result<ReplayResponse> {
        let execution = if through_proxy {
            let proxy_port = {
                let guard = self.state.proxy.read();
                guard
                    .as_ref()
                    .filter(|p| p.status() == ProxyStatus::Running)
                    .map(|p| p.config().port)
            }
            .ok_or_else(|| {
                PostGateError::InvalidState(
                    "Cannot route replay through proxy: local proxy is not running".into(),
                )
            })?;
            let ca_pem = self
                .state
                .get_or_init_ca()
                .ok()
                .map(|ca| ca.get_ca_pem().to_string());
            replay::execute_request_via_proxy(&request, proxy_port, ca_pem.as_deref()).await
        } else {
            replay::execute_request(&request).await
        };

        let (response, error) = match &execution {
            Ok(resp) => (Some(resp.clone()), None),
            Err(err) => (None, Some(err.to_string())),
        };

        // Record BOTH successful and failed sends so Replay history is complete.
        let db = self.state.get_database().await?;
        let history = RequestHistory {
            id: Uuid::new_v4().to_string(),
            saved_request_id: (!request.id.is_empty()).then(|| request.id.clone()),
            request,
            response,
            error,
            executed_at: chrono::Utc::now().timestamp_millis(),
        };
        let _ = db.save_history(&history).await;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        execution
    }

    pub async fn execute_saved_request_by_id(
        &self,
        id: &str,
        through_proxy: bool,
    ) -> Result<ReplayResponse> {
        let request = self
            .get_saved_request(id)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("Saved request '{}' not found", id)))?;
        self.execute_replay_with_options(request, through_proxy)
            .await
    }

    pub async fn get_request_history(&self, limit: Option<i32>) -> Result<Vec<RequestHistory>> {
        let db = self.state.get_database().await?;
        db.get_history(limit.unwrap_or(50)).await
    }

    pub async fn clear_request_history(&self) -> Result<()> {
        let db = self.state.get_database().await?;
        db.clear_history().await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(())
    }

    pub async fn import_capture_to_replay(
        &self,
        id: &str,
        collection_id: Option<String>,
    ) -> Result<SavedRequest> {
        // Use unredacted live capture headers when available so the imported
        // Replay request can actually authenticate cleanly.
        let captured = self.get_capture(id, false).await?.ok_or_else(|| {
            PostGateError::NotFound(format!("Captured request '{}' not found", id))
        })?;
        let now = chrono::Utc::now().timestamp_millis();
        let req_headers_map = captured.request_headers.unwrap_or_default();
        let req_content_type = req_headers_map
            .iter()
            .find_map(|(k, v)| k.eq_ignore_ascii_case("content-type").then(|| v.clone()));

        let headers = req_headers_map
            .into_iter()
            .map(|(key, value)| KeyValuePair {
                key,
                value,
                enabled: true,
                description: None,
            })
            .collect();
        let url_obj = url::Url::parse(&captured.url).ok();
        let query_params = url_obj
            .as_ref()
            .map(|url| {
                url.query_pairs()
                    .map(|(key, value)| KeyValuePair {
                        key: key.to_string(),
                        value: value.to_string(),
                        enabled: true,
                        description: None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let base_url = url_obj
            .map(|mut url| {
                url.set_query(None);
                url.to_string()
            })
            .unwrap_or_else(|| captured.url.clone());

        let body = self
            .get_capture_body(CaptureBodyInput {
                id: id.to_string(),
                side: CaptureBodySide::Request,
                source: CaptureBodySource::Auto,
                encoding: CaptureBodyEncoding::Auto,
                max_bytes: Some(1024 * 1024),
                redact: false,
            })
            .await?
            .and_then(|body| {
                if body.content.is_empty() {
                    return None;
                }
                Some(match body.encoding.as_str() {
                    "utf8" => RequestBody::Raw {
                        content: body.content,
                        content_type: req_content_type
                            .or(body.content_type)
                            .unwrap_or_else(|| "text/plain".to_string()),
                    },
                    _ => RequestBody::Binary {
                        file_name: None,
                        data: Some(body.content),
                    },
                })
            })
            .unwrap_or(RequestBody::None);

        let request = SavedRequest {
            id: Uuid::new_v4().to_string(),
            name: format!("{} {}", captured.method, captured.path),
            collection_id,
            method: captured.method,
            url: base_url,
            headers,
            query_params,
            body,
            created_at: now,
            updated_at: now,
        };
        let db = self.state.get_database().await?;
        db.save_request(&request).await?;
        self.state.emit_ui(REPLAY_CHANGED_EVENT, ());
        Ok(request)
    }
}

fn build_collection_tree(
    collections: Vec<Collection>,
    requests: Vec<SavedRequest>,
) -> CollectionTree {
    let known_ids: std::collections::HashSet<String> =
        collections.iter().map(|c| c.id.clone()).collect();

    let mut requests_by_collection: HashMap<Option<String>, Vec<SavedRequest>> = HashMap::new();
    for request in requests {
        let key = request
            .collection_id
            .clone()
            .filter(|cid| known_ids.contains(cid));
        requests_by_collection
            .entry(key)
            .or_default()
            .push(request);
    }

    let mut collections_by_parent: HashMap<Option<String>, Vec<Collection>> = HashMap::new();
    for collection in &collections {
        // Surface collections with missing/deleted parent_id at root instead of losing them.
        let parent_key = collection
            .parent_id
            .clone()
            .filter(|pid| known_ids.contains(pid));
        collections_by_parent
            .entry(parent_key)
            .or_default()
            .push(collection.clone());
    }

    fn build_node(
        collection: Collection,
        collections_by_parent: &HashMap<Option<String>, Vec<Collection>>,
        requests_by_collection: &HashMap<Option<String>, Vec<SavedRequest>>,
        visited: &mut std::collections::HashSet<String>,
    ) -> Option<CollectionNode> {
        if !visited.insert(collection.id.clone()) {
            return None;
        }
        let children = collections_by_parent
            .get(&Some(collection.id.clone()))
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| build_node(c, collections_by_parent, requests_by_collection, visited))
            .collect();

        let requests = requests_by_collection
            .get(&Some(collection.id.clone()))
            .cloned()
            .unwrap_or_default();

        Some(CollectionNode {
            collection,
            children,
            requests,
        })
    }

    let mut visited = std::collections::HashSet::with_capacity(collections.len());
    let mut root_collections: Vec<CollectionNode> = collections_by_parent
        .get(&None)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| {
            build_node(
                c,
                &collections_by_parent,
                &requests_by_collection,
                &mut visited,
            )
        })
        .collect();

    // If pre-existing DB rows contained a disconnected cycle, surface one entry
    // per cycle at the root so the user can still view/delete them safely.
    for collection in collections {
        if !visited.contains(&collection.id) {
            if let Some(node) = build_node(
                collection,
                &collections_by_parent,
                &requests_by_collection,
                &mut visited,
            ) {
                root_collections.push(node);
            }
        }
    }

    let root_requests = requests_by_collection
        .get(&None)
        .cloned()
        .unwrap_or_default();

    CollectionTree {
        collections: root_collections,
        root_requests,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_collection_tree_survives_cycles_and_orphans_without_stack_overflow() {
        let cols = vec![
            Collection {
                id: "a".into(),
                name: "A".into(),
                parent_id: Some("b".into()),
                created_at: 0,
                updated_at: 0,
            },
            Collection {
                id: "b".into(),
                name: "B".into(),
                parent_id: Some("a".into()),
                created_at: 0,
                updated_at: 0,
            },
            Collection {
                id: "orphan".into(),
                name: "Orphan".into(),
                parent_id: Some("deleted-parent".into()),
                created_at: 0,
                updated_at: 0,
            },
        ];
        let tree = build_collection_tree(cols, Vec::new());
        assert_eq!(tree.collections.len(), 2);
    }
}
