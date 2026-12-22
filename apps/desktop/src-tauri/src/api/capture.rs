use super::{
    CaptureBodyEncoding, CaptureBodyInput, CaptureBodyResult, CaptureBodySide, CaptureBodySource,
    CaptureDiffResult, CaptureSearchInput, CaptureSearchResult, CaptureWaitInput,
    CaptureWaitResult, ClearCaptureEvent, HeaderDiffEntry, PostGateApi,
};
use crate::capture_index::{capture_matches, CaptureIndexQuery};
use crate::error::{PostGateError, Result};
use crate::state::{redact_capture_headers, CapturedRequestData, RequestEventType, StreamMessage};
use crate::storage::StoredCapturedRequest;
use crate::stream_index::{StreamMessagesPage, StreamSessionSummary};
use base64::{engine::general_purpose, Engine as _};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

const PERSISTED_SCAN_PAGE_SIZE: i32 = 500;
/// Keep generated cURL commands small enough to paste.
const MAX_CURL_BODY_BYTES: usize = 256 * 1024;
/// Linux rejects a single argument over 128 KiB; larger bodies go through stdin.
const MAX_CURL_ARGUMENT_BYTES: usize = 100 * 1024;
/// Largest page `search_captures` returns.
const MAX_HAR_ENTRIES: usize = 500;
const HAR_TRUNCATED_COMMENT: &str = "Body truncated by PostGate";
pub(crate) const CAPTURE_CLEARED_EVENT: &str = "capture:cleared";

impl PostGateApi {
    pub async fn search_captures(&self, input: CaptureSearchInput) -> Result<CaptureSearchResult> {
        let offset = input
            .cursor
            .as_deref()
            .and_then(|cursor| cursor.parse::<usize>().ok())
            .unwrap_or(0);
        let limit = input.limit.unwrap_or(50).clamp(1, 500);
        let query = CaptureIndexQuery {
            search: input.search,
            methods: input.methods,
            hosts: input.hosts,
            protocols: input.protocols,
            status_codes: input.status_codes,
            content_types: input.content_types,
            has_rules: input.has_rules,
            since: input.since,
            until: input.until,
            offset: 0,
            limit,
        };

        let mut merged = self.state.capture_index.matching(&query);
        let mut seen: HashSet<_> = merged.iter().map(|item| item.id.clone()).collect();

        // Only scan persisted SQLite history if persistence is enabled or DB has rows.
        let storage = self.state.get_captured_storage().await?;
        let mut page = 1;
        loop {
            let persisted = storage
                .get_requests_paginated(page, PERSISTED_SCAN_PAGE_SIZE)
                .await?;
            if persisted.items.is_empty() {
                break;
            }
            for stored in persisted.items {
                if seen.contains(&stored.id) {
                    continue;
                }
                let data = stored_to_capture_data(stored);
                if !capture_matches(&data, &query) {
                    continue;
                }
                seen.insert(data.id.clone());
                merged.push(data);
            }

            if !persisted.has_more {
                break;
            }
            page += 1;
        }

        merged.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| b.id.cmp(&a.id)));

        let total = merged.len();
        let start = offset.min(total);
        let mut items = merged
            .into_iter()
            .skip(start)
            .take(limit)
            .collect::<Vec<_>>();

        if input.redact {
            for item in &mut items {
                redact_capture_headers(item);
            }
        }

        let next_offset = start + items.len();
        let has_more = next_offset < total;
        Ok(CaptureSearchResult {
            total,
            has_more,
            cursor: has_more.then(|| next_offset.to_string()),
            items,
        })
    }

    pub async fn get_capture(&self, id: &str, redact: bool) -> Result<Option<CapturedRequestData>> {
        if let Some(mut data) = self.state.capture_index.get(id) {
            if redact {
                redact_capture_headers(&mut data);
            }
            return Ok(Some(data));
        }

        let storage = self.state.get_captured_storage().await?;
        let mut data = storage.get_request(id).await?.map(stored_to_capture_data);
        if redact {
            if let Some(data) = &mut data {
                redact_capture_headers(data);
            }
        }
        Ok(data)
    }

    /// Wait in real time for a captured request matching `input` filters.
    /// Subscribes to `AppState.request_tx` BEFORE checking recent in-memory
    /// captures (when `since` is set) so agents never miss a fast request.
    pub async fn wait_for_capture(&self, input: CaptureWaitInput) -> Result<CaptureWaitResult> {
        let mut rx = self.state.request_tx.subscribe();
        let timeout_ms = input.timeout_ms.unwrap_or(15_000).clamp(100, 120_000);
        let query = CaptureIndexQuery {
            search: input.search.clone(),
            methods: input.methods.clone(),
            hosts: input.hosts.clone(),
            protocols: input.protocols.clone(),
            status_codes: input.status_codes.clone(),
            content_types: input.content_types.clone(),
            has_rules: input.has_rules,
            since: input.since,
            until: None,
            offset: 0,
            limit: 50,
        };

        // Check already-recorded requests since `since` first (race-free!).
        if input.since.is_some() {
            let mut existing = self.state.capture_index.matching(&query);
            existing.sort_by_key(|a| a.timestamp);
            if let Some(mut found) = existing.into_iter().find(|item| {
                !input.completed_only || item.response_status.is_some() || item.error.is_some()
            }) {
                if input.redact {
                    redact_capture_headers(&mut found);
                }
                return Ok(CaptureWaitResult {
                    matched: true,
                    timed_out: false,
                    item: Some(found),
                });
            }
        }

        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok(CaptureWaitResult {
                    matched: false,
                    timed_out: true,
                    item: None,
                });
            }
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(event)) => {
                    let is_terminal = matches!(
                        event.event_type,
                        RequestEventType::Completed | RequestEventType::Error
                    );
                    if input.completed_only && !is_terminal {
                        continue;
                    }
                    if capture_matches(&event.data, &query) {
                        let mut data = event.data;
                        if input.redact {
                            redact_capture_headers(&mut data);
                        }
                        return Ok(CaptureWaitResult {
                            matched: true,
                            timed_out: false,
                            item: Some(data),
                        });
                    }
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    return Ok(CaptureWaitResult {
                        matched: false,
                        timed_out: false,
                        item: None,
                    });
                }
                Err(_) => {
                    return Ok(CaptureWaitResult {
                        matched: false,
                        timed_out: true,
                        item: None,
                    });
                }
            }
        }
    }

    pub async fn get_capture_body(
        &self,
        input: CaptureBodyInput,
    ) -> Result<Option<CaptureBodyResult>> {
        let is_request = matches!(input.side, CaptureBodySide::Request);
        let max_bytes = input
            .max_bytes
            .unwrap_or(1024 * 1024)
            .clamp(1, 10 * 1024 * 1024);

        let memory = async {
            let stored = if is_request {
                self.state.body_storage.get_request_body(&input.id).await
            } else {
                self.state.body_storage.get_response_body(&input.id).await
            };
            if stored.is_some() {
                return stored;
            }
            if let Some(meta) = self.state.capture_index.get(&input.id) {
                let is_known_empty = if is_request {
                    meta.request_size == 0
                        && (meta.response_status.is_some() || meta.error.is_some())
                } else {
                    meta.response_size == Some(0)
                };
                if is_known_empty {
                    return Some(crate::proxy::CapturedBody::empty());
                }
            }
            None
        };

        let (source, body, original_size, captured_truncated) = match input.source {
            CaptureBodySource::Memory => match memory.await {
                Some(body) => ("memory", body.data.to_vec(), body.size, body.truncated),
                None => return Ok(None),
            },
            CaptureBodySource::Persisted => {
                let storage = self.state.get_captured_storage().await?;
                match storage.get_body(&input.id, is_request).await? {
                    Some(body) => {
                        let len = body.len();
                        ("persisted", body.to_vec(), len, false)
                    }
                    None => return Ok(None),
                }
            }
            CaptureBodySource::Auto => {
                if let Some(body) = memory.await {
                    ("memory", body.data.to_vec(), body.size, body.truncated)
                } else {
                    let storage = self.state.get_captured_storage().await?;
                    match storage.get_body(&input.id, is_request).await? {
                        Some(body) => {
                            let len = body.len();
                            ("persisted", body.to_vec(), len, false)
                        }
                        None => return Ok(None),
                    }
                }
            }
        };

        // Pick the right side's Content-Type & Content-Encoding (request headers for
        // request side, response headers / metadata content_type for response side).
        let meta = self.get_capture(&input.id, false).await?;
        let content_type = meta.as_ref().and_then(|m| {
            if is_request {
                m.request_headers
                    .as_ref()
                    .and_then(|hdrs| find_header_ci(hdrs, "content-type"))
            } else {
                m.response_headers
                    .as_ref()
                    .and_then(|hdrs| find_header_ci(hdrs, "content-type"))
                    .or_else(|| m.content_type.clone())
            }
        });
        let content_encoding = meta.as_ref().and_then(|m| {
            let hdrs = if is_request {
                m.request_headers.as_ref()
            } else {
                m.response_headers.as_ref()
            };
            hdrs.and_then(|h| find_header_ci(h, "content-encoding"))
        });

        let decompressed = crate::proxy::decompress_body_bounded(
            &bytes::Bytes::from(body.clone()),
            content_encoding.as_deref(),
            crate::proxy::MAX_DECOMPRESSED_BODY_SIZE,
        );
        let decoded = decompressed.is_some();
        let body: Vec<u8> = decompressed.map(|bytes| bytes.to_vec()).unwrap_or(body);
        let decoded_size = original_size.max(body.len());

        let limited_len = body.len().min(max_bytes);
        let limited = &body[..limited_len];
        let max_truncated = limited_len < body.len();
        let sha256 = Sha256::digest(&body);
        let sha256 = sha256
            .iter()
            .map(|byte| format!("{:02x}", byte))
            .collect::<String>();

        let (encoding, content) =
            encode_body_content(limited, content_type.as_deref(), &input.encoding);

        Ok(Some(CaptureBodyResult {
            id: input.id.clone(),
            side: if is_request { "request" } else { "response" }.to_string(),
            source: source.to_string(),
            content_type,
            size: decoded_size,
            captured_bytes: limited_len,
            truncated: captured_truncated || max_truncated,
            encoding,
            decoded,
            content,
            sha256,
            redacted: false,
        }))
    }

    pub async fn clear_capture_memory(&self) {
        self.state.clear_captured_memory().await;
        self.state.emit_ui(
            CAPTURE_CLEARED_EVENT,
            ClearCaptureEvent {
                scope: "memory".to_string(),
                before_timestamp: None,
            },
        );
    }

    pub async fn clear_capture_history(&self) -> Result<()> {
        self.state.clear_captured_all().await?;
        self.state.emit_ui(
            CAPTURE_CLEARED_EVENT,
            ClearCaptureEvent {
                scope: "all".to_string(),
                before_timestamp: None,
            },
        );
        Ok(())
    }

    pub async fn clear_capture_history_before(&self, timestamp: i64) -> Result<u64> {
        let storage = self.state.get_captured_storage().await?;
        let deleted = storage.clear_before(timestamp).await?;
        // Search merges the in-memory index with history, so drop them there too.
        let removed = self.state.capture_index.remove_before(timestamp);
        for id in &removed {
            self.state.body_storage.remove(id).await;
        }
        self.state.emit_ui(
            CAPTURE_CLEARED_EVENT,
            ClearCaptureEvent {
                scope: "before".to_string(),
                before_timestamp: Some(timestamp),
            },
        );
        Ok(deleted.max(removed.len() as u64))
    }

    pub async fn get_captured_history_count(&self) -> Result<i64> {
        let storage = self.state.get_captured_storage().await?;
        storage.count().await
    }

    /// Generate a ready-to-run `curl` command from a captured request.
    pub async fn capture_to_curl(&self, id: &str, redact: bool) -> Result<String> {
        let req = self
            .get_capture(id, redact)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("Captured request '{}' not found", id)))?;

        let body = self
            .get_capture_body(CaptureBodyInput {
                id: id.to_string(),
                side: CaptureBodySide::Request,
                source: CaptureBodySource::Auto,
                encoding: CaptureBodyEncoding::Auto,
                max_bytes: Some(MAX_CURL_BODY_BYTES),
                redact,
            })
            .await?
            .filter(|body| !body.content.is_empty());
        if body.as_ref().is_some_and(|body| body.truncated) {
            return Err(PostGateError::InvalidState(format!(
                "The request body is larger than {} KiB or was not captured completely, so a cURL command would send a cut-off body",
                MAX_CURL_BODY_BYTES / 1024
            )));
        }
        let decoded = body.as_ref().is_some_and(|body| body.decoded);

        let mut parts = vec![format!("curl -X {}", shell_escape(&req.method))];
        if let Some(headers) = &req.request_headers {
            let mut keys: Vec<&String> = headers.keys().collect();
            keys.sort();
            for key in keys {
                let lower = key.to_ascii_lowercase();
                if matches!(lower.as_str(), "host" | "content-length" | "connection") {
                    continue;
                }
                // The body below is already decompressed.
                if decoded && lower == "content-encoding" {
                    continue;
                }
                if let Some(val) = headers.get(key) {
                    parts.push(format!("-H {}", shell_escape(&format!("{key}: {val}"))));
                }
            }
        }

        let mut stdin = None;
        if let Some(body) = body {
            if body.encoding == "utf8"
                && !body.content.contains('\0')
                && body.content.len() <= MAX_CURL_ARGUMENT_BYTES
            {
                parts.push(format!("--data-raw {}", shell_escape(&body.content)));
            } else {
                // Binary or large bodies cannot be passed as a shell argument.
                let encoded = if body.encoding == "base64" {
                    body.content
                } else {
                    general_purpose::STANDARD.encode(body.content)
                };
                stdin = Some(format!("printf '%s' '{encoded}' | base64 --decode | "));
                parts.push("--data-binary @-".to_string());
            }
        }

        parts.push(shell_escape(&req.url));
        Ok(format!(
            "{}{}",
            stdin.unwrap_or_default(),
            parts.join(" \\\n  ")
        ))
    }

    /// Export matching or specified captures as a HAR 1.2 JSON value.
    pub async fn export_har(
        &self,
        ids: Option<Vec<String>>,
        search: Option<CaptureSearchInput>,
        include_bodies: bool,
        redact: bool,
    ) -> Result<serde_json::Value> {
        let mut omitted = 0;
        let items: Vec<CapturedRequestData> = if let Some(ids) = ids {
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(item) = self.get_capture(&id, redact).await? {
                    out.push(item);
                }
            }
            out
        } else {
            let mut query = search.unwrap_or_default();
            query.redact = redact;
            query.limit = query.limit.or(Some(MAX_HAR_ENTRIES));
            let result = self.search_captures(query).await?;
            omitted = result.total - result.items.len();
            result.items
        };

        let mut entries = Vec::with_capacity(items.len());
        for item in items {
            let req_headers: Vec<serde_json::Value> = item
                .request_headers
                .as_ref()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| serde_json::json!({ "name": k, "value": v }))
                        .collect()
                })
                .unwrap_or_default();
            let res_headers: Vec<serde_json::Value> = item
                .response_headers
                .as_ref()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| serde_json::json!({ "name": k, "value": v }))
                        .collect()
                })
                .unwrap_or_default();

            let req_body = if include_bodies {
                self.get_capture_body(CaptureBodyInput {
                    id: item.id.clone(),
                    side: CaptureBodySide::Request,
                    source: CaptureBodySource::Auto,
                    encoding: CaptureBodyEncoding::Auto,
                    max_bytes: Some(512 * 1024),
                    redact,
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };
            let res_body = if include_bodies {
                self.get_capture_body(CaptureBodyInput {
                    id: item.id.clone(),
                    side: CaptureBodySide::Response,
                    source: CaptureBodySource::Auto,
                    encoding: CaptureBodyEncoding::Auto,
                    max_bytes: Some(512 * 1024),
                    redact,
                })
                .await
                .ok()
                .flatten()
            } else {
                None
            };

            let started = chrono::DateTime::from_timestamp_millis(item.timestamp)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default();

            let query_string: Vec<serde_json::Value> = url::Url::parse(&item.url)
                .map(|url| {
                    url.query_pairs()
                        .map(|(name, value)| serde_json::json!({ "name": name, "value": value }))
                        .collect()
                })
                .unwrap_or_default();

            let mut request_obj = serde_json::json!({
                "method": item.method,
                "url": item.url,
                "httpVersion": item.protocol,
                "headers": req_headers,
                "queryString": query_string,
                "cookies": [],
                "headersSize": -1,
                "bodySize": item.request_size,
            });
            if let Some(rb) = req_body {
                request_obj["postData"] = serde_json::json!({
                    "mimeType": rb.content_type.unwrap_or_else(|| "application/octet-stream".into()),
                    "text": rb.content,
                });
                if rb.encoding == "base64" {
                    // HAR 1.2 has no field for this on requests; `encoding` is
                    // the same extension other tools use for binary postData.
                    request_obj["postData"]["encoding"] = "base64".into();
                }
                if rb.truncated {
                    request_obj["postData"]["comment"] = HAR_TRUNCATED_COMMENT.into();
                }
            }

            let mut content_obj = serde_json::json!({
                "size": item.response_size.unwrap_or(0),
                "mimeType": item.content_type.clone().unwrap_or_else(|| "application/octet-stream".into()),
            });
            if let Some(rb) = res_body {
                content_obj["text"] = serde_json::Value::String(rb.content);
                if rb.encoding == "base64" {
                    content_obj["encoding"] = serde_json::Value::String("base64".into());
                }
                if rb.truncated {
                    content_obj["comment"] = HAR_TRUNCATED_COMMENT.into();
                }
            }

            let timings = if let Some(ref t) = item.timing {
                serde_json::json!({
                    "send": 0,
                    "connect": t.connect_ms.unwrap_or(-1.0),
                    "wait": t.wait_ms.unwrap_or(0.0),
                    "receive": t.receive_ms.unwrap_or(0.0),
                })
            } else {
                serde_json::json!({
                    "send": 0,
                    "wait": item.duration_ms.unwrap_or(0),
                    "receive": 0,
                })
            };

            entries.push(serde_json::json!({
                "startedDateTime": started,
                "time": item.duration_ms.unwrap_or(0),
                "request": request_obj,
                "response": {
                    "status": item.response_status.unwrap_or(0),
                    "statusText": "",
                    "httpVersion": item.protocol,
                    "headers": res_headers,
                    "cookies": [],
                    "content": content_obj,
                    "redirectURL": "",
                    "headersSize": -1,
                    "bodySize": item.response_size.unwrap_or(0),
                },
                "cache": {},
                "timings": timings,
            }));
        }

        let mut har = serde_json::json!({
            "log": {
                "version": "1.2",
                "creator": {
                    "name": "PostGate",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "entries": entries,
            }
        });
        if omitted > 0 {
            har["log"]["comment"] = format!(
                "{omitted} older matching captures are not included; use cursor/limit or ids to export them"
            )
            .into();
        }
        Ok(har)
    }

    /// Compare two captured requests (status, timing, headers, body SHA-256).
    pub async fn diff_captures(
        &self,
        left_id: &str,
        right_id: &str,
        redact: bool,
    ) -> Result<CaptureDiffResult> {
        let left = self
            .get_capture(left_id, redact)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("Left capture '{}' not found", left_id)))?;
        let right = self
            .get_capture(right_id, redact)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("Right capture '{}' not found", right_id)))?;

        let req_diffs = diff_header_maps(
            left.request_headers.as_ref(),
            right.request_headers.as_ref(),
        );
        let res_diffs = diff_header_maps(
            left.response_headers.as_ref(),
            right.response_headers.as_ref(),
        );

        let left_req_body = self
            .get_capture_body(CaptureBodyInput {
                id: left_id.to_string(),
                side: CaptureBodySide::Request,
                source: CaptureBodySource::Auto,
                encoding: CaptureBodyEncoding::Base64,
                max_bytes: Some(1024 * 1024),
                redact,
            })
            .await?;
        let right_req_body = self
            .get_capture_body(CaptureBodyInput {
                id: right_id.to_string(),
                side: CaptureBodySide::Request,
                source: CaptureBodySource::Auto,
                encoding: CaptureBodyEncoding::Base64,
                max_bytes: Some(1024 * 1024),
                redact,
            })
            .await?;
        let left_res_body = self
            .get_capture_body(CaptureBodyInput {
                id: left_id.to_string(),
                side: CaptureBodySide::Response,
                source: CaptureBodySource::Auto,
                encoding: CaptureBodyEncoding::Base64,
                max_bytes: Some(1024 * 1024),
                redact,
            })
            .await?;
        let right_res_body = self
            .get_capture_body(CaptureBodyInput {
                id: right_id.to_string(),
                side: CaptureBodySide::Response,
                source: CaptureBodySource::Auto,
                encoding: CaptureBodyEncoding::Base64,
                max_bytes: Some(1024 * 1024),
                redact,
            })
            .await?;

        Ok(CaptureDiffResult {
            left_id: left_id.to_string(),
            right_id: right_id.to_string(),
            method_changed: left.method != right.method,
            url_changed: left.url != right.url,
            status_left: left.response_status,
            status_right: right.response_status,
            duration_left_ms: left.duration_ms,
            duration_right_ms: right.duration_ms,
            request_size_left: left.request_size,
            request_size_right: right.request_size,
            response_size_left: left.response_size,
            response_size_right: right.response_size,
            request_header_diffs: req_diffs,
            response_header_diffs: res_diffs,
            request_body_equal: match (left_req_body, right_req_body) {
                (Some(a), Some(b)) => Some(a.sha256 == b.sha256),
                (None, None) => Some(true),
                _ => Some(false),
            },
            response_body_equal: match (left_res_body, right_res_body) {
                (Some(a), Some(b)) => Some(a.sha256 == b.sha256),
                (None, None) => Some(true),
                _ => Some(false),
            },
        })
    }

    // ==================== WebSocket / SSE Stream Inspection ====================

    pub fn list_streams(&self, limit: Option<usize>) -> Vec<StreamSessionSummary> {
        self.state.stream_index.list(limit.unwrap_or(50))
    }

    pub fn get_stream_messages(
        &self,
        connection_id: &str,
        offset: Option<usize>,
        limit: Option<usize>,
    ) -> Option<StreamMessagesPage> {
        self.state
            .stream_index
            .get_messages(connection_id, offset.unwrap_or(0), limit.unwrap_or(100))
    }

    pub async fn wait_stream_message(
        &self,
        connection_id: Option<&str>,
        contains: Option<&str>,
        timeout_ms: Option<u64>,
    ) -> Option<(String, StreamMessage)> {
        let mut rx = self.state.stream_broadcast_tx.subscribe();
        let timeout_ms = timeout_ms.unwrap_or(15_000).clamp(100, 120_000);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(event)) => {
                    if let Some(cid) = connection_id {
                        if event.connection_id != cid {
                            continue;
                        }
                    }
                    if let Some(needle) = contains {
                        if !event.message.data.contains(needle) {
                            continue;
                        }
                    }
                    return Some((event.connection_id, event.message));
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => return None,
                Err(_) => return None,
            }
        }
    }
}

fn find_header_ci(headers: &HashMap<String, String>, name: &str) -> Option<String> {
    headers
        .iter()
        .find_map(|(k, v)| k.eq_ignore_ascii_case(name).then(|| v.clone()))
}

fn diff_header_maps(
    left: Option<&HashMap<String, String>>,
    right: Option<&HashMap<String, String>>,
) -> Vec<HeaderDiffEntry> {
    let mut keys: BTreeSet<String> = BTreeSet::new();
    if let Some(m) = left {
        for k in m.keys() {
            keys.insert(k.to_ascii_lowercase());
        }
    }
    if let Some(m) = right {
        for k in m.keys() {
            keys.insert(k.to_ascii_lowercase());
        }
    }
    let mut diffs = Vec::new();
    for key in keys {
        let lv = left.and_then(|m| find_header_ci(m, &key));
        let rv = right.and_then(|m| find_header_ci(m, &key));
        if lv != rv {
            diffs.push(HeaderDiffEntry {
                name: key,
                left: lv,
                right: rv,
            });
        }
    }
    diffs
}

fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub(crate) fn stored_to_capture_data(stored: StoredCapturedRequest) -> CapturedRequestData {
    CapturedRequestData {
        id: stored.id,
        timestamp: stored.timestamp,
        method: stored.method,
        url: stored.url,
        host: stored.host,
        path: stored.path,
        request_headers: stored.request_headers,
        response_status: stored.response_status,
        response_headers: stored.response_headers,
        duration_ms: stored.duration_ms,
        matched_rules: stored.matched_rules,
        protocol: stored.protocol,
        content_type: stored.content_type,
        request_size: stored.request_size,
        response_size: stored.response_size,
        error: stored.error,
        tls_version: stored.tls_version,
        remote_addr: stored.remote_addr,
        timing: None,
    }
}

fn encode_body_content(
    bytes: &[u8],
    content_type: Option<&str>,
    requested: &CaptureBodyEncoding,
) -> (String, String) {
    match requested {
        CaptureBodyEncoding::Utf8 => (
            "utf8".to_string(),
            String::from_utf8_lossy(bytes).to_string(),
        ),
        CaptureBodyEncoding::Base64 => (
            "base64".to_string(),
            general_purpose::STANDARD.encode(bytes),
        ),
        CaptureBodyEncoding::Auto => match std::str::from_utf8(bytes) {
            Ok(text) => ("utf8".to_string(), text.to_string()),
            Err(err) if looks_textual(content_type) && err.error_len().is_none() => {
                // Only trailing multi-byte UTF-8 truncation at `max_bytes` boundary.
                (
                    "utf8".to_string(),
                    String::from_utf8_lossy(&bytes[..err.valid_up_to()]).to_string(),
                )
            }
            Err(_) => (
                "base64".to_string(),
                general_purpose::STANDARD.encode(bytes),
            ),
        },
    }
}

fn looks_textual(content_type: Option<&str>) -> bool {
    let Some(content_type) = content_type else {
        return false;
    };
    let content_type = content_type.to_ascii_lowercase();
    content_type.starts_with("text/")
        || content_type.contains("json")
        || content_type.contains("xml")
        || content_type.contains("javascript")
        || content_type.contains("html")
        || content_type.contains("css")
        || content_type.contains("form")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::CapturedBody;
    use crate::state::AppState;
    use bytes::Bytes;
    use std::sync::Arc;

    fn api() -> (tempfile::TempDir, PostGateApi) {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());
        (dir, PostGateApi::new(state))
    }

    fn record(api: &PostGateApi, id: &str, timestamp: i64, headers: &[(&str, &str)], body: Bytes) {
        api.state.capture_index.record(CapturedRequestData {
            id: id.into(),
            timestamp,
            method: "POST".into(),
            url: "https://example.com/x?a=1&b=two%20words".into(),
            request_headers: Some(
                headers
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            ),
            request_size: body.len() as u64,
            ..Default::default()
        });
        api.state
            .body_storage
            .store_request_body_sync(id, CapturedBody::new(body, false));
    }

    #[tokio::test]
    async fn curl_drops_content_encoding_for_decoded_bodies() {
        use std::io::Write;
        let (_dir, api) = api();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(b"{\"a\":1}").unwrap();
        record(
            &api,
            "gz",
            1,
            &[("Content-Encoding", "gzip"), ("Accept", "*/*")],
            Bytes::from(gz.finish().unwrap()),
        );
        let curl = api.capture_to_curl("gz", false).await.unwrap();
        assert!(curl.contains("--data-raw '{\"a\":1}'"), "{curl}");
        assert!(!curl.to_lowercase().contains("content-encoding"), "{curl}");
        assert!(curl.contains("Accept: */*"), "{curl}");
    }

    #[tokio::test]
    async fn curl_pipes_binary_bodies_and_rejects_oversized_ones() {
        let (_dir, api) = api();
        record(&api, "bin", 1, &[], Bytes::from_static(&[0xff, 0x00, 0xfe]));
        let curl = api.capture_to_curl("bin", false).await.unwrap();
        assert!(
            curl.starts_with("printf '%s' '/wD+' | base64 --decode | curl "),
            "{curl}"
        );
        assert!(curl.contains("--data-binary @-"), "{curl}");

        record(
            &api,
            "big",
            1,
            &[],
            Bytes::from(vec![b'a'; MAX_CURL_BODY_BYTES + 1]),
        );
        assert!(api.capture_to_curl("big", false).await.is_err());
    }

    #[tokio::test]
    async fn har_exports_more_than_a_default_page_and_reports_omissions() {
        let (_dir, api) = api();
        for i in 0..MAX_HAR_ENTRIES + 1 {
            record(&api, &format!("r{i}"), i as i64, &[], Bytes::from_static(&[0xff]));
        }
        let har = api.export_har(None, None, true, true).await.unwrap();
        let entries = har["log"]["entries"].as_array().unwrap();
        assert_eq!(entries.len(), MAX_HAR_ENTRIES);
        assert!(har["log"]["comment"].as_str().unwrap().starts_with("1 older"));
        let request = &entries[0]["request"];
        assert_eq!(request["queryString"][1]["value"], "two words");
        assert_eq!(request["postData"]["encoding"], "base64");

        let one = api
            .export_har(Some(vec!["r0".into()]), None, false, true)
            .await
            .unwrap();
        assert!(one["log"].get("comment").is_none());
    }

    #[tokio::test]
    async fn clear_before_also_drops_live_captures() {
        let (_dir, api) = api();
        record(&api, "old", 1, &[], Bytes::from_static(b"x"));
        record(&api, "new", 10, &[], Bytes::from_static(b"x"));
        assert_eq!(api.clear_capture_history_before(5).await.unwrap(), 1);
        let found = api
            .search_captures(CaptureSearchInput::default())
            .await
            .unwrap();
        assert_eq!(found.items.len(), 1);
        assert_eq!(found.items[0].id, "new");
        assert!(api.state.body_storage.get_request_body("old").await.is_none());
    }
}
