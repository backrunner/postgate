use crate::capture_index::CaptureIndex;
use crate::cert::CertificateAuthority;
use crate::debug::{
    ConsoleLog, DebugServer, DebugSession, DebugStatus, PageError, PageNetworkRequest,
    SessionManager,
};
use crate::mcp::manager::McpRuntime;
use crate::plugin::PluginManager;
use crate::proxy::{BodyStorage, ProxyServer};
use crate::rules::RuleEngine;
use crate::storage::{CapturedRequestStorage, Database};
use dashmap::DashMap;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{broadcast, mpsc, Mutex as AsyncMutex, OnceCell, Semaphore};

/// Application-wide shared state
pub struct AppState {
    pub app_handle: AppHandle,
    pub ca: Arc<RwLock<Option<CertificateAuthority>>>,
    pub proxy: Arc<RwLock<Option<ProxyServer>>>,
    pub rule_engine: Arc<RuleEngine>,
    pub request_tx: broadcast::Sender<CapturedRequestEvent>,
    pub body_storage: Arc<BodyStorage>,
    pub capture_index: Arc<CaptureIndex>,
    pub plugin_manager: tokio::sync::RwLock<PluginManager>,
    pub plugins_dir: PathBuf,
    pub data_dir: PathBuf,
    /// In-memory values store (whistle-compatible `{name}` references).
    /// Populated lazily from SQLite on first access; kept in sync by the
    /// values commands.
    pub values_store: Arc<DashMap<String, String>>,
    /// Whether `values_store` has been populated from the database yet.
    values_loaded: AtomicBool,
    database: OnceCell<std::sync::Arc<Database>>,
    debug_server: tokio::sync::RwLock<Option<Arc<DebugServer>>>,
    pub mcp_runtime: tokio::sync::RwLock<Option<McpRuntime>>,
    debug_session_manager: Arc<SessionManager>,
    // Captured request persistence
    captured_storage: OnceCell<Arc<CapturedRequestStorage>>,
    persistence_enabled: AtomicBool,
    /// Monotonic generation bumped on every "Clear captured" action so queued
    /// IPC / SQLite persistence batches from before the clear are discarded
    /// instead of resurrecting deleted rows or racing `remove_dir_all`.
    clear_generation: AtomicU64,
    /// Serializes active persistence writes against `clear_all()` filesystem
    /// and SQLite cleanup.
    persist_clear_lock: AsyncMutex<()>,
    /// Async channel for offloading `app_handle.emit` off the proxy hot path.
    /// Populated on first use via `ensure_emit_worker`.
    emit_tx: OnceLock<mpsc::Sender<(u64, CapturedRequestEvent)>>,
    /// Single ordered persistence channel carrying both metadata upserts and
    /// body writes so metadata batches always commit before dependent bodies
    /// under SQLite WAL mode.
    persist_tx: OnceLock<mpsc::Sender<(u64, PersistJob)>>,
    /// Bounds total in-flight body bytes queued in `persist_tx` (64 bodies) so
    /// slow disk IO cannot exhaust RAM while metadata still gets 4096 slots.
    body_persist_sem: Arc<Semaphore>,
    /// Bounded channel for high-frequency SSE/WebSocket UI events. Stream
    /// frames must never wait on the Tauri IPC pipe.
    stream_tx: OnceLock<mpsc::Sender<StreamUiEvent>>,
    /// Running count of request events dropped because `emit_tx` was full
    /// or because the broadcast channel had no capacity. Previously each
    /// drop emitted its own tracing::warn, which at 100 req/s turned into
    /// a log flood (and itself a memory pressure vector via tracing
    /// buffers). We now log a single summary warning at most once per
    /// DROP_LOG_INTERVAL_MS.
    dropped_events: AtomicU64,
    /// Epoch-ms when we last emitted a "dropped N events" warning; 0 means
    /// never. Used to rate-limit the warning to at most one per interval.
    last_drop_warn_ms: AtomicI64,
}

impl AppState {
    pub fn new(app_handle: AppHandle) -> crate::error::Result<Self> {
        let (request_tx, _) = broadcast::channel(10000);

        // Get app data directory
        let data_dir = app_handle
            .path()
            .app_data_dir()
            .map_err(|error| crate::error::PostGateError::Storage(error.to_string()))?;

        let plugins_dir = data_dir.join("plugins");
        let plugin_manager = PluginManager::new(plugins_dir.clone());
        let debug_session_manager = SessionManager::new();

        Ok(Self {
            app_handle,
            ca: Arc::new(RwLock::new(None)),
            proxy: Arc::new(RwLock::new(None)),
            rule_engine: Arc::new(RuleEngine::new()),
            request_tx,
            body_storage: Arc::new(BodyStorage::default()),
            capture_index: Arc::new(CaptureIndex::default()),
            plugin_manager: tokio::sync::RwLock::new(plugin_manager),
            plugins_dir,
            data_dir,
            values_store: Arc::new(DashMap::new()),
            values_loaded: AtomicBool::new(false),
            database: OnceCell::new(),
            debug_server: tokio::sync::RwLock::new(None),
            mcp_runtime: tokio::sync::RwLock::new(None),
            debug_session_manager,
            captured_storage: OnceCell::new(),
            persistence_enabled: AtomicBool::new(false),
            clear_generation: AtomicU64::new(0),
            persist_clear_lock: AsyncMutex::new(()),
            emit_tx: OnceLock::new(),
            persist_tx: OnceLock::new(),
            body_persist_sem: Arc::new(Semaphore::new(64)),
            stream_tx: OnceLock::new(),
            dropped_events: AtomicU64::new(0),
            last_drop_warn_ms: AtomicI64::new(0),
        })
    }

    /// Get or initialize the database (single-flight via `OnceCell` so startup
    /// callers never race on SQLite WAL initialization or open duplicate pools).
    pub async fn get_database(&self) -> crate::error::Result<std::sync::Arc<Database>> {
        let db = self
            .database
            .get_or_try_init(|| async {
                let db_path = self.data_dir.join("postgate.db");
                Ok::<_, crate::error::PostGateError>(std::sync::Arc::new(
                    Database::new(&db_path).await?,
                ))
            })
            .await?;
        Ok(Arc::clone(db))
    }

    /// Ensure the in-memory values store is populated from the database.
    /// Safe to call multiple times; subsequent calls are cheap.
    pub async fn ensure_values_loaded(&self) -> crate::error::Result<()> {
        if self.values_loaded.load(Ordering::Relaxed) {
            return Ok(());
        }
        let db = self.get_database().await?;
        let entries = db.list_values().await?;
        self.values_store.clear();
        for entry in entries {
            self.values_store.insert(entry.name, entry.content);
        }
        self.values_loaded.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Get or initialize captured request storage (single-flight via `OnceCell`).
    pub async fn get_captured_storage(&self) -> crate::error::Result<Arc<CapturedRequestStorage>> {
        let storage = self
            .captured_storage
            .get_or_try_init(|| async {
                let db = self.get_database().await?;
                Ok::<_, crate::error::PostGateError>(Arc::new(CapturedRequestStorage::new(
                    db.pool().clone(),
                    &self.data_dir,
                )))
            })
            .await?;
        Ok(Arc::clone(storage))
    }

    #[inline]
    pub fn current_clear_generation(&self) -> u64 {
        self.clear_generation.load(Ordering::Acquire)
    }

    /// Clear in-memory captured bodies + index and fence queued IPC events.
    pub async fn clear_captured_memory(&self) {
        self.clear_generation.fetch_add(1, Ordering::AcqRel);
        self.body_storage.clear().await;
        self.capture_index.clear();
    }

    /// Clear both in-memory and SQLite/filesystem captured history while
    /// fencing and serializing against background persistence batches.
    pub async fn clear_captured_all(&self) -> crate::error::Result<()> {
        self.clear_generation.fetch_add(1, Ordering::AcqRel);
        self.body_storage.clear().await;
        self.capture_index.clear();
        let _guard = self.persist_clear_lock.lock().await;
        let storage = self.get_captured_storage().await?;
        storage.clear_all().await?;
        Ok(())
    }

    /// Set whether persistence is enabled
    pub fn set_persistence_enabled(&self, enabled: bool) {
        self.persistence_enabled.store(enabled, Ordering::Relaxed);
    }

    /// Check if persistence is enabled
    pub fn is_persistence_enabled(&self) -> bool {
        self.persistence_enabled.load(Ordering::Relaxed)
    }

    /// Initialize or get the Certificate Authority (loads from disk if exists)
    pub fn get_or_init_ca(&self) -> crate::error::Result<CertificateAuthority> {
        let mut ca_guard = self.ca.write();

        if let Some(ref ca) = *ca_guard {
            return Ok(ca.clone());
        }

        // Load existing CA or generate new one (persists to disk)
        let ca = CertificateAuthority::load_or_create(&self.data_dir)?;
        *ca_guard = Some(ca.clone());

        Ok(ca)
    }

    /// Emit a request event to the frontend and persist asynchronously.
    ///
    /// Prefer [`Self::emit_request_event_owned`] on hot paths to avoid cloning
    /// the event before redacting sensitive headers in place.
    pub fn emit_request_event(self: &Arc<Self>, event: &CapturedRequestEvent) {
        self.emit_request_event_owned(event.clone());
    }

    /// Emit an owned request event without extra cloning. Redacts sensitive
    /// headers in place, updates the in-memory index, and dispatches to
    /// bounded background workers for persistence and Tauri IPC.
    pub fn emit_request_event_owned(self: &Arc<Self>, mut event: CapturedRequestEvent) {
        let generation = self.current_clear_generation();
        redact_capture_headers(&mut event.data);
        self.capture_index.record(event.data.clone());

        // Broadcast for in-process subscribers — skip the clone cost if no
        // one is listening (there are currently no subscribers in tree, but
        // the API is retained for future use).
        if self.request_tx.receiver_count() > 0 && self.request_tx.send(event.clone()).is_err() {
            self.record_drop();
        }

        if self.is_persistence_enabled()
            && self
                .ensure_persist_worker()
                .try_send((generation, PersistJob::Request(Box::new(event.data.clone()))))
                .is_err()
        {
            self.record_drop();
        }

        let tx = self.ensure_emit_worker();
        // try_send keeps the hot path non-blocking. If the worker is saturated
        // (e.g. frontend paused), drop the event rather than back-pressure the
        // proxy — the UI is informational, not critical correctness.
        if let Err(e) = tx.try_send((generation, event)) {
            self.record_drop();
            match e {
                mpsc::error::TrySendError::Full(_) => {
                    // Full queue is the common failure mode during a
                    // capture burst; log at most once per window.
                }
                mpsc::error::TrySendError::Closed(_) => {
                    // This shouldn't happen unless the worker panicked —
                    // warn unconditionally so it shows up.
                    tracing::error!("Emit worker queue closed; cannot emit request event");
                }
            }
        }
    }

    /// Rate-limited drop accounting. Increments the counter and, if the
    /// configured interval has elapsed, emits a single summary warning
    /// covering all drops since the last warning.
    fn record_drop(&self) {
        const DROP_LOG_INTERVAL_MS: i64 = 5_000;

        self.dropped_events.fetch_add(1, Ordering::Relaxed);
        let now = chrono::Utc::now().timestamp_millis();
        let last = self.last_drop_warn_ms.load(Ordering::Relaxed);
        if now - last < DROP_LOG_INTERVAL_MS {
            return;
        }
        // CAS so only one thread wins the right to log — otherwise a burst
        // of drops would all pass the check above and re-flood the log.
        if self
            .last_drop_warn_ms
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let count = self.dropped_events.swap(0, Ordering::Relaxed);
        if count > 0 {
            tracing::warn!(
                dropped = count,
                window_ms = DROP_LOG_INTERVAL_MS,
                "capture queue saturated — dropping non-critical UI/persistence events"
            );
        }
    }

    /// Emit a request event only if capture is enabled for this request.
    /// Used to implement whistle `disable://capture` — the request still
    /// proxies normally, but no UI / persistence trace is left.
    pub fn emit_request_event_if(self: &Arc<Self>, capture: bool, event: &CapturedRequestEvent) {
        if !capture {
            return;
        }
        self.emit_request_event(event);
    }

    /// Start (lazily) the background task that drains the emit queue. One
    /// task per `AppState`; returns the sender.
    ///
    /// Opportunistically coalesces already-queued burst events into a single
    /// `proxy:request-batch` IPC message (zero added delay when idle, since
    /// single events still emit immediately via `proxy:request`).
    fn ensure_emit_worker(self: &Arc<Self>) -> &mpsc::Sender<(u64, CapturedRequestEvent)> {
        self.emit_tx.get_or_init(|| {
            const MAX_IPC_BATCH: usize = 64;
            let (tx, mut rx) = mpsc::channel::<(u64, CapturedRequestEvent)>(4096);
            let this = self.clone();
            tokio::spawn(async move {
                let mut batch = Vec::with_capacity(MAX_IPC_BATCH);
                while let Some((first_gen, first)) = rx.recv().await {
                    batch.clear();
                    let min_gen = this.current_clear_generation();
                    if first_gen >= min_gen {
                        batch.push(first);
                    }
                    while batch.len() < MAX_IPC_BATCH {
                        match rx.try_recv() {
                            Ok((gen, ev)) => {
                                if gen >= this.current_clear_generation() {
                                    batch.push(ev);
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    if batch.is_empty() {
                        continue;
                    }
                    if batch.len() == 1 {
                        if let Err(e) = this.app_handle.emit("proxy:request", &batch[0]) {
                            tracing::warn!("Failed to emit request event: {}", e);
                        }
                    } else if let Err(e) = this.app_handle.emit("proxy:request-batch", &batch) {
                        tracing::warn!("Failed to emit request event batch: {}", e);
                    }
                }
            });
            tx
        })
    }

    /// Unified background worker that drains request metadata and body writes
    /// in order, always committing metadata batches before writing any bodies
    /// drained in the same cycle so SQLite WAL readers never miss parent rows.
    fn ensure_persist_worker(self: &Arc<Self>) -> &mpsc::Sender<(u64, PersistJob)> {
        self.persist_tx.get_or_init(|| {
            const MAX_PERSIST_BATCH: usize = 128;
            let (tx, mut rx) = mpsc::channel::<(u64, PersistJob)>(4096);
            let this = self.clone();
            tokio::spawn(async move {
                let mut req_batch = Vec::with_capacity(MAX_PERSIST_BATCH);
                let mut body_batch = Vec::with_capacity(32);
                while let Some(first) = rx.recv().await {
                    req_batch.clear();
                    body_batch.clear();

                    let mut push_job = |(gen, job): (u64, PersistJob)| {
                        if gen < this.current_clear_generation() {
                            return;
                        }
                        match job {
                            PersistJob::Request(req) => req_batch.push(*req),
                            PersistJob::Body(body) => body_batch.push((gen, body)),
                        }
                    };

                    push_job(first);
                    for _ in 1..MAX_PERSIST_BATCH {
                        match rx.try_recv() {
                            Ok(next) => push_job(next),
                            Err(_) => break,
                        }
                    }

                    if req_batch.is_empty() && body_batch.is_empty() {
                        continue;
                    }

                    let _clear_guard = this.persist_clear_lock.lock().await;
                    let active_gen = this.current_clear_generation();

                    if !req_batch.is_empty() {
                        if let Err(e) = this.persist_requests_batch(&req_batch).await {
                            tracing::warn!("Failed to persist captured requests: {}", e);
                        }
                    }

                    for (gen, job) in body_batch.drain(..) {
                        if gen < active_gen || this.current_clear_generation() != active_gen {
                            continue;
                        }
                        if let Err(e) = this
                            .persist_body_internal(job.request_id, job.body, job.is_request)
                            .await
                        {
                            tracing::warn!("Failed to persist body: {}", e);
                        }
                    }
                }
            });
            tx
        })
    }

    /// Persist a batch of captured requests to storage in a single SQLite
    /// transaction when multiple items are queued.
    async fn persist_requests_batch(&self, batch: &[CapturedRequestData]) -> crate::error::Result<()> {
        let storage = self.get_captured_storage().await?;
        storage.save_requests_batch(batch).await?;
        Ok(())
    }

    /// Persist body data asynchronously
    pub fn persist_body(
        self: &Arc<Self>,
        request_id: String,
        body: bytes::Bytes,
        is_request: bool,
    ) {
        if !self.is_persistence_enabled() {
            return;
        }

        let Ok(permit) = Arc::clone(&self.body_persist_sem).try_acquire_owned() else {
            self.record_drop();
            return;
        };

        let generation = self.current_clear_generation();
        let tx = self.ensure_persist_worker();
        if tx
            .try_send((
                generation,
                PersistJob::Body(BodyPersistJob {
                    request_id,
                    body,
                    is_request,
                    _permit: permit,
                }),
            ))
            .is_err()
        {
            self.record_drop();
        }
    }

    async fn persist_body_internal(
        &self,
        request_id: String,
        body: bytes::Bytes,
        is_request: bool,
    ) -> crate::error::Result<()> {
        let storage = self.get_captured_storage().await?;
        storage.save_body(&request_id, &body, is_request).await?;
        Ok(())
    }

    // Debug server methods

    /// Start the debug WebSocket server
    pub async fn start_debug_server(&self, port: u16) -> Result<(), String> {
        let mut server_guard = self.debug_server.write().await;

        if server_guard.is_some() {
            return Err("Debug server is already running".to_string());
        }

        let server = DebugServer::new(Arc::clone(&self.debug_session_manager));
        server.start(port).await?;
        *server_guard = Some(server);

        // Emit event to frontend
        let _ = self.app_handle.emit("debug:server_started", port);

        Ok(())
    }

    /// Stop the debug server
    pub async fn stop_debug_server(&self) {
        let mut server_guard = self.debug_server.write().await;

        if let Some(server) = server_guard.take() {
            server.stop().await;
        }

        let _ = self.app_handle.emit("debug:server_stopped", ());
    }

    /// Get debug server status
    pub async fn get_debug_status(&self) -> Result<DebugStatus, String> {
        let server_guard = self.debug_server.read().await;

        if let Some(ref server) = *server_guard {
            Ok(server.get_status().await)
        } else {
            Ok(DebugStatus {
                is_running: false,
                port: 9229,
                session_count: 0,
                total_logs: 0,
            })
        }
    }

    /// Port used by debug:// script injection. Falls back to the default so
    /// injected pages still target the conventional endpoint before the debug
    /// server has been started by the rules UI.
    pub async fn debug_port_for_injection(&self) -> u16 {
        let server_guard = self.debug_server.read().await;
        if let Some(ref server) = *server_guard {
            server.port().await
        } else {
            9229
        }
    }

    /// Get all debug sessions
    pub fn get_debug_sessions(&self) -> Vec<DebugSession> {
        self.debug_session_manager.get_sessions()
    }

    /// Get console logs
    pub fn get_console_logs(
        &self,
        session_id: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Vec<ConsoleLog> {
        if let Some(sid) = session_id {
            self.debug_session_manager
                .get_console_logs(sid, limit, offset)
        } else {
            self.debug_session_manager.get_all_console_logs(limit)
        }
    }

    /// Clear console logs
    pub fn clear_console_logs(&self, session_id: Option<&str>) {
        if let Some(sid) = session_id {
            self.debug_session_manager.clear_console_logs(sid);
        } else {
            self.debug_session_manager.clear_all();
        }
    }

    /// Get page errors
    pub fn get_page_errors(&self, session_id: &str) -> Vec<PageError> {
        self.debug_session_manager.get_page_errors(session_id)
    }

    /// Get page-level network requests captured by the injected debug script
    pub fn get_network_requests(&self, session_id: &str) -> Vec<PageNetworkRequest> {
        self.debug_session_manager.get_network_requests(session_id)
    }

    /// Clear all debug data
    pub fn clear_all_debug_data(&self) {
        self.debug_session_manager.clear_all();
    }

    /// Remove a debug session
    pub fn remove_debug_session(&self, session_id: &str) {
        self.debug_session_manager.remove_session(session_id);
    }

    // ==================== Streaming Events (SSE/WebSocket) ====================

    /// Emit a stream message event to the frontend
    pub fn emit_stream_message(self: &Arc<Self>, event: &StreamMessageEvent) {
        let tx = self.ensure_stream_worker();
        if tx.try_send(StreamUiEvent::Message(event.clone())).is_err() {
            self.record_drop();
        }
    }

    /// Emit a stream ended event to the frontend
    pub fn emit_stream_ended(self: &Arc<Self>, event: &StreamEndedEvent) {
        let tx = self.ensure_stream_worker();
        if tx.try_send(StreamUiEvent::Ended(event.clone())).is_err() {
            self.record_drop();
        }
    }

    fn ensure_stream_worker(self: &Arc<Self>) -> &mpsc::Sender<StreamUiEvent> {
        self.stream_tx.get_or_init(|| {
            let (tx, mut rx) = mpsc::channel::<StreamUiEvent>(4096);
            let app_handle = self.app_handle.clone();
            tokio::spawn(async move {
                while let Some(event) = rx.recv().await {
                    match event {
                        StreamUiEvent::Message(event) => {
                            if let Err(e) = app_handle.emit("proxy:stream-message", &event) {
                                tracing::warn!("Failed to emit stream message event: {}", e);
                            }
                        }
                        StreamUiEvent::Ended(event) => {
                            if let Err(e) = app_handle.emit("proxy:stream-ended", &event) {
                                tracing::warn!("Failed to emit stream ended event: {}", e);
                            }
                        }
                    }
                }
            });
            tx
        })
    }
}

enum PersistJob {
    Request(Box<CapturedRequestData>),
    Body(BodyPersistJob),
}

struct BodyPersistJob {
    request_id: String,
    body: bytes::Bytes,
    is_request: bool,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

enum StreamUiEvent {
    Message(StreamMessageEvent),
    Ended(StreamEndedEvent),
}

/// Event sent when a request is captured or updated
#[derive(Debug, Clone, serde::Serialize)]
pub struct CapturedRequestEvent {
    pub id: String,
    #[serde(rename = "eventType")]
    pub event_type: RequestEventType,
    pub data: CapturedRequestData,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestEventType {
    Started,
    Completed,
    Error,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CapturedRequestData {
    pub id: String,
    pub timestamp: i64,
    pub method: String,
    pub url: String,
    pub host: String,
    pub path: String,
    #[serde(rename = "requestHeaders", skip_serializing_if = "Option::is_none")]
    pub request_headers: Option<std::collections::HashMap<String, String>>,
    #[serde(rename = "responseStatus", skip_serializing_if = "Option::is_none")]
    pub response_status: Option<u16>,
    #[serde(rename = "responseHeaders", skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<std::collections::HashMap<String, String>>,
    #[serde(rename = "durationMs", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(rename = "matchedRules")]
    pub matched_rules: Vec<String>,
    pub protocol: String,
    #[serde(rename = "contentType", skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(rename = "requestSize")]
    pub request_size: u64,
    #[serde(rename = "responseSize", skip_serializing_if = "Option::is_none")]
    pub response_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(rename = "tlsVersion", skip_serializing_if = "Option::is_none")]
    pub tls_version: Option<String>,
    #[serde(rename = "remoteAddr", skip_serializing_if = "Option::is_none")]
    pub remote_addr: Option<String>,
}

impl CapturedRequestEvent {
    fn redacted_sensitive_headers(&self) -> Self {
        let mut event = self.clone();
        redact_capture_headers(&mut event.data);
        event
    }
}

pub(crate) fn redact_capture_headers(data: &mut CapturedRequestData) {
    if let Some(headers) = &mut data.request_headers {
        redact_headers(headers);
    }
    if let Some(headers) = &mut data.response_headers {
        redact_headers(headers);
    }
}

pub(crate) fn redact_headers(headers: &mut HashMap<String, String>) {
    for (name, value) in headers.iter_mut() {
        if is_sensitive_header(name) {
            *value = "[redacted]".to_string();
        }
    }
}

#[inline]
fn is_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("set-cookie")
        || name.eq_ignore_ascii_case("proxy-authorization")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sensitive_headers_case_insensitively() {
        let mut headers = HashMap::from([
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("cookie".to_string(), "sid=secret".to_string()),
            ("Set-Cookie".to_string(), "sid=secret; HttpOnly".to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
        ]);

        redact_headers(&mut headers);

        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("[redacted]")
        );
        assert_eq!(
            headers.get("cookie").map(String::as_str),
            Some("[redacted]")
        );
        assert_eq!(
            headers.get("Set-Cookie").map(String::as_str),
            Some("[redacted]")
        );
        assert_eq!(
            headers.get("Content-Type").map(String::as_str),
            Some("application/json")
        );
    }
}

// ==================== Streaming Events (SSE/WebSocket) ====================

/// Event sent when a stream message is received (SSE event or WebSocket frame)
#[derive(Debug, Clone, serde::Serialize)]
pub struct StreamMessageEvent {
    /// Connection/request ID this message belongs to
    #[serde(rename = "connectionId")]
    pub connection_id: String,
    /// The stream message data
    pub message: StreamMessage,
}

/// A single message in a stream (SSE event or WebSocket frame)
#[derive(Debug, Clone, serde::Serialize)]
pub struct StreamMessage {
    /// Unique message ID
    pub id: String,
    /// Timestamp when the message was captured
    pub timestamp: i64,
    /// Direction of the message
    pub direction: StreamDirection,
    /// Type of the message
    #[serde(rename = "messageType")]
    pub message_type: StreamMessageType,
    /// Message data (text content or base64 encoded binary)
    pub data: String,
    /// Whether the data is base64 encoded
    #[serde(rename = "isBase64")]
    pub is_base64: bool,
    /// Size in bytes
    pub size: usize,
}

/// Direction of a stream message
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamDirection {
    /// Message from server to client (downstream)
    Inbound,
    /// Message from client to server (upstream)
    Outbound,
}

/// Type of stream message
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamMessageType {
    // SSE types
    SseEvent,

    // WebSocket types
    WsText,
    WsBinary,
    WsPing,
    WsPong,
    WsClose,
}

/// Event sent when a stream connection ends
#[derive(Debug, Clone, serde::Serialize)]
pub struct StreamEndedEvent {
    /// Connection/request ID
    #[serde(rename = "connectionId")]
    pub connection_id: String,
    /// Total messages received
    #[serde(rename = "messageCount")]
    pub message_count: u64,
    /// Total bytes transferred
    #[serde(rename = "totalBytes")]
    pub total_bytes: u64,
    /// Duration in milliseconds
    #[serde(rename = "durationMs")]
    pub duration_ms: u64,
    /// Close reason (if any)
    #[serde(rename = "closeReason", skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
}
