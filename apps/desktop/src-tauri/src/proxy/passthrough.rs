//! Response body wrapper that streams data to the client while capturing a
//! copy for the UI / persistence layer, emitting the `Completed` event once
//! the stream ends.
//!
//! The old code path collected the entire upstream body before forwarding
//! anything to the client, so browser-visible TTFB was `upstream_ttfb +
//! full_body_download`. Whistle streams by default — this module brings
//! PostGate in line when no matched rule rewrites the body.

use crate::proxy::body::{BodyStorage, BoundedBodyAccumulator, CapturedBody, MAX_BODY_SIZE};
use crate::rules::ResponseModification;
use crate::state::{
    AppState, CapturedRequestData, CapturedRequestEvent, RequestEventType, RequestTiming,
};
use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

/// Apply a `ResponseModification` to an upstream response header map. This
/// centralizes:
///
/// * `headers_to_remove` — `resHeaders://-X-Foo` style removals.
/// * `cookies` — `Set-Cookie` entries produced by `resCookies://` actions.
/// * Body-was-replaced hygiene — strips stale `content-encoding` /
///   `transfer-encoding` / `content-length` when the bytes no longer match
///   what upstream sent, otherwise the browser trips on length mismatch
///   (`ERR_EMPTY_RESPONSE` / decoding failure).
///
/// `new_body_len` is `Some(n)` in the buffering path where we replaced the
/// body; `None` in the streaming path where the upstream body flows through
/// unchanged.
pub fn finalize_response_headers(
    upstream_headers: &HashMap<String, String>,
    modification: &ResponseModification,
    new_body_len: Option<usize>,
) -> HashMap<String, String> {
    // Start from the upstream headers but layer the modification's header
    // overrides on top. The applicator returns `modification.headers` as a
    // fully merged set (it starts from the upstream headers too), so we use
    // it directly.
    let mut final_headers = modification.headers.clone();

    // Drop explicitly removed headers.
    for name in &modification.headers_to_remove {
        final_headers.remove(&name.to_lowercase());
    }

    // Appending set-cookie from `resCookies://` actions. HTTP allows multiple
    // Set-Cookie headers; our flat header map keys on lowercase name so we
    // fold additional values with `\r\nset-cookie: ` — hyper's HeaderMap
    // accepts multi-value headers when we `append`, but callers that
    // serialize through this flat map need a single string. We join with
    // `, ` which works for RFC-compliant readers; anything sensitive to
    // multiple raw Set-Cookie lines should use hyper's HeaderMap directly.
    if !modification.cookies.is_empty() {
        let existing = final_headers.remove("set-cookie");
        let mut combined = existing.unwrap_or_default();
        for cookie in &modification.cookies {
            if !combined.is_empty() {
                combined.push_str(", ");
            }
            combined.push_str(cookie);
        }
        final_headers.insert("set-cookie".to_string(), combined);
    }

    // If the body was replaced in the buffering path, the upstream's
    // length/encoding headers are stale — even when the replacement happens
    // to match the upstream `Content-Length` byte-for-byte.
    let _ = upstream_headers;
    if let Some(len) = new_body_len {
        final_headers.remove("content-encoding");
        final_headers.remove("transfer-encoding");
        final_headers.insert("content-length".to_string(), len.to_string());
    }

    final_headers
}

/// Microsecond timing snapshot captured up to response headers arrival so
/// `PassthroughCapturingBody` / `pump_incoming_into_h2` can compute exact
/// per-phase timings (`ruleMatchMs`, `connectMs`, `waitMs`, `receiveMs`,
/// `totalMs`) upon stream completion.
#[derive(Clone)]
pub struct PassthroughTimingBase {
    pub rule_match_us: u64,
    pub connect_tls_us: u64,
    pub wait_us: u64,
    pub headers_received_at: std::time::Instant,
    pub connection_reused: bool,
}

impl PassthroughTimingBase {
    pub fn build_timing(&self, start_time: std::time::Instant) -> RequestTiming {
        let total_ms = start_time.elapsed().as_secs_f64() * 1000.0;
        let receive_ms = self.headers_received_at.elapsed().as_secs_f64() * 1000.0;
        let connect_ms = self.connect_tls_us as f64 / 1000.0;
        let wait_ms = (self.wait_us.saturating_sub(self.connect_tls_us)) as f64 / 1000.0;
        RequestTiming {
            rule_match_ms: Some(self.rule_match_us as f64 / 1000.0),
            connect_ms: Some(connect_ms),
            wait_ms: Some(wait_ms),
            receive_ms: Some(receive_ms),
            total_ms,
            connection_reused: self.connection_reused,
        }
    }
}

/// Metadata carried alongside the streaming body so we can emit a proper
/// `Completed` event when the stream ends.
#[derive(Clone)]
pub struct PassthroughMeta {
    pub request_id: String,
    pub timestamp: i64,
    pub method: String,
    pub url: String,
    pub host: String,
    pub path: String,
    pub request_headers: HashMap<String, String>,
    pub response_status: u16,
    pub response_headers: HashMap<String, String>,
    pub matched_rules: Vec<String>,
    pub protocol: String,
    pub content_type: Option<String>,
    pub request_size: Arc<AtomicU64>,
    pub start_time: std::time::Instant,
    pub timing_base: Option<PassthroughTimingBase>,
    pub persistence_enabled: bool,
    pub tls_version: Option<String>,
    pub remote_addr: Option<String>,
    /// Whether whistle `disable://capture` is NOT set, i.e. the UI / storage
    /// should still receive the Completed event. When false the streaming
    /// body wrapper proxies bytes normally but doesn't emit.
    pub capture: bool,
}

pub struct PassthroughCapturingBody {
    inner: Incoming,
    meta: Option<PassthroughMeta>,
    app_state: Arc<AppState>,
    body_storage: Arc<BodyStorage>,
    accum: BoundedBodyAccumulator,
    total_bytes: u64,
    capture: bool,
    ended: bool,
}

impl PassthroughCapturingBody {
    pub fn new(
        inner: Incoming,
        meta: PassthroughMeta,
        app_state: Arc<AppState>,
        body_storage: Arc<BodyStorage>,
    ) -> Self {
        let capture = meta.capture;
        let hint = inner.size_hint().lower().min(MAX_BODY_SIZE as u64) as usize;
        Self {
            inner,
            meta: Some(meta),
            app_state,
            body_storage,
            accum: BoundedBodyAccumulator::new(MAX_BODY_SIZE, hint),
            total_bytes: 0,
            capture,
            ended: false,
        }
    }

    fn finish(&mut self, error: Option<String>) {
        if self.ended {
            return;
        }
        self.ended = true;
        let Some(meta) = self.meta.take() else {
            return;
        };
        if !meta.capture {
            return;
        }

        let collected = self.accum.take_bytes();
        let duration = meta.start_time.elapsed().as_millis() as u64;
        let response_size = self.total_bytes;
        let truncated = self.accum.is_truncated() || response_size as usize > collected.len();
        let persist_body = if response_size > 0 {
            let stored = CapturedBody {
                data: collected.clone(),
                size: response_size as usize,
                truncated,
            };
            self.body_storage
                .store_response_body_sync(&meta.request_id, stored);
            meta.persistence_enabled.then_some(collected)
        } else {
            None
        };

        let request_id_for_body = persist_body.as_ref().map(|_| meta.request_id.clone());

        let timing = meta
            .timing_base
            .as_ref()
            .map(|tb| tb.build_timing(meta.start_time));

        let event_type = if error.is_some() {
            RequestEventType::Error
        } else {
            RequestEventType::Completed
        };

        // Move all metadata fields (Strings, HashMaps, Vec) directly with zero clones.
        self.app_state.emit_request_event_owned(CapturedRequestEvent {
            id: meta.request_id.clone(),
            event_type,
            data: CapturedRequestData {
                id: meta.request_id,
                timestamp: meta.timestamp,
                method: meta.method,
                url: meta.url,
                host: meta.host,
                path: meta.path,
                request_headers: Some(meta.request_headers),
                response_status: Some(meta.response_status),
                response_headers: Some(meta.response_headers),
                duration_ms: Some(duration),
                matched_rules: meta.matched_rules,
                protocol: meta.protocol,
                content_type: meta.content_type,
                request_size: meta.request_size.load(Ordering::Relaxed),
                response_size: Some(response_size),
                error,
                tls_version: meta.tls_version,
                remote_addr: meta.remote_addr,
                timing,
            },
        });

        if let (Some(req_id), Some(body_bytes)) = (request_id_for_body, persist_body) {
            self.app_state.persist_body(req_id, body_bytes, false);
        }
    }
}

impl Body for PassthroughCapturingBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Self::Data>, Self::Error>>> {
        let inner = Pin::new(&mut self.inner);

        match inner.poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    self.total_bytes += data.len() as u64;
                    // Cap how much we actually buffer for the UI; bytes flow
                    // to the client regardless.
                    if self.capture {
                        self.accum.push_bytes(data);
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => {
                self.finish(Some(e.to_string()));
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                self.finish(None);
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for PassthroughCapturingBody {
    fn drop(&mut self) {
        if !self.ended {
            self.finish(None);
        }
    }
}
