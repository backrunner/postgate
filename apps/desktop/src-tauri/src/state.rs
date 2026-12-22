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
use crate::stream_index::StreamIndex;
use dashmap::DashMap;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{broadcast, mpsc, Mutex as AsyncMutex, OnceCell, Semaphore};

/// Application-wide shared state
pub struct AppState {
    pub app_handle: Option<AppHandle>,
    pub ca: Arc<RwLock<Option<CertificateAuthority>>>,
    pub proxy: Arc<RwLock<Option<ProxyServer>>>,
    /// Serializes `start_proxy` and `stop_proxy` across async `.await` points
    /// so concurrent GUI/MCP calls cannot race and leak duplicate listeners.
    pub proxy_lifecycle_lock: AsyncMutex<()>,
    pub rule_engine: Arc<RuleEngine>,
    pub request_tx: broadcast::Sender<CapturedRequestEvent>,
    pub stream_broadcast_tx: broadcast::Sender<StreamMessageEvent>,
    pub body_storage: Arc<BodyStorage>,
    pub capture_index: Arc<CaptureIndex>,
    pub stream_index: Arc<StreamIndex>,
    pub plugin_manager: tokio::sync::RwLock<PluginManager>,
    pub plugins_dir: PathBuf,
    pub data_dir: PathBuf,
    /// In-memory values store (whistle-compatible `{name}` references).
    /// Populated lazily from SQLite on first access; kept in sync by the
    /// values commands.
    pub values_store: Arc<DashMap<String, String>>,
    /// Single-flight guard ensuring `values_store` is populated from SQLite
    /// exactly once without concurrent clear/reload races.
    values_loaded: OnceCell<()>,
    database: OnceCell<std::sync::Arc<Database>>,
    debug_server: tokio::sync::RwLock<Option<Arc<DebugServer>>>,
    /// Lock-free mirror of the active debug server port (default 9229) so
    /// HTML injection never acquires two async `RwLock`s on the hot path.
    debug_port: AtomicU16,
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
    /// Zero-lock background capture ingestion channel. Proxy request tasks
    /// only `try_send` here so `CaptureIndex`, header redaction, broadcast,
    /// persistence, and Tauri IPC never block the forwarding hot path.
    capture_tx: OnceLock<mpsc::Sender<(u64, CaptureJob)>>,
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
        let data_dir = app_handle
            .path()
            .app_data_dir()
            .map_err(|error| crate::error::PostGateError::Storage(error.to_string()))?;

        Self::with_data_dir(Some(app_handle), data_dir)
    }

    /// Create a headless `AppState` backed by an explicit data directory
    /// without requiring a live Tauri window/AppHandle (used by benchmarks,
    /// integration tests, and headless runtimes).
    pub fn new_headless(data_dir: PathBuf) -> crate::error::Result<Self> {
        Self::with_data_dir(None, data_dir)
    }

    fn with_data_dir(
        app_handle: Option<AppHandle>,
        data_dir: PathBuf,
    ) -> crate::error::Result<Self> {
        let (request_tx, _) = broadcast::channel(10000);
        let (stream_broadcast_tx, _) = broadcast::channel(4096);

        let plugins_dir = data_dir.join("plugins");
        let plugin_manager = PluginManager::new(plugins_dir.clone());
        let debug_session_manager = SessionManager::new();

        Ok(Self {
            app_handle,
            ca: Arc::new(RwLock::new(None)),
            proxy: Arc::new(RwLock::new(None)),
            proxy_lifecycle_lock: AsyncMutex::new(()),
            rule_engine: Arc::new(RuleEngine::new()),
            request_tx,
            stream_broadcast_tx,
            body_storage: Arc::new(BodyStorage::default()),
            capture_index: Arc::new(CaptureIndex::default()),
            stream_index: Arc::new(StreamIndex::default()),
            plugin_manager: tokio::sync::RwLock::new(plugin_manager),
            plugins_dir,
            data_dir,
            values_store: Arc::new(DashMap::new()),
            values_loaded: OnceCell::new(),
            database: OnceCell::new(),
            debug_server: tokio::sync::RwLock::new(None),
            debug_port: AtomicU16::new(9229),
            mcp_runtime: tokio::sync::RwLock::new(None),
            debug_session_manager,
            captured_storage: OnceCell::new(),
            persistence_enabled: AtomicBool::new(false),
            clear_generation: AtomicU64::new(0),
            persist_clear_lock: AsyncMutex::new(()),
            capture_tx: OnceLock::new(),
            emit_tx: OnceLock::new(),
            persist_tx: OnceLock::new(),
            body_persist_sem: Arc::new(Semaphore::new(64)),
            stream_tx: OnceLock::new(),
            dropped_events: AtomicU64::new(0),
            last_drop_warn_ms: AtomicI64::new(0),
        })
    }

    /// Emit a UI synchronization event when attached to a Tauri desktop app.
    pub fn emit_ui<S: serde::Serialize + Clone>(&self, event: &str, payload: S) {
        if let Some(ref app_handle) = self.app_handle {
            if let Err(error) = app_handle.emit(event, payload) {
                tracing::warn!("Failed to emit UI event '{}': {}", event, error);
            }
        }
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
    /// Uses single-flight `OnceCell` so concurrent first requests never race
    /// or transiently clear `values_store`.
    pub async fn ensure_values_loaded(&self) -> crate::error::Result<()> {
        self.values_loaded
            .get_or_try_init(|| async {
                let db = self.get_database().await?;
                let entries = db.list_values().await?;
                self.values_store.clear();
                for entry in entries {
                    self.values_store.insert(entry.name, entry.content);
                }
                Ok::<(), crate::error::PostGateError>(())
            })
            .await?;
        Ok(())
    }

    /// Obtain a lock-free plugin invocation handle so proxy tasks drop BOTH
    /// `plugin_manager` and `runtimes` read locks before `.await`ing V8.
    pub async fn plugin_call_handle(
        &self,
        plugin_id: &str,
    ) -> crate::error::Result<crate::plugin::PluginCallHandle> {
        let manager = self.plugin_manager.read().await;
        manager.call_handle(plugin_id).await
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

    /// Clear in-memory captured bodies + index + streams and fence queued IPC events.
    pub async fn clear_captured_memory(&self) {
        self.clear_generation.fetch_add(1, Ordering::AcqRel);
        self.body_storage.clear().await;
        self.capture_index.clear();
        self.stream_index.clear();
    }

    /// Clear both in-memory and SQLite/filesystem captured history while
    /// fencing and serializing against background persistence batches.
    pub async fn clear_captured_all(&self) -> crate::error::Result<()> {
        self.clear_generation.fetch_add(1, Ordering::AcqRel);
        self.body_storage.clear().await;
        self.capture_index.clear();
        self.stream_index.clear();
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

    /// Emit an owned request event off the proxy hot path.
    ///
    /// Proxy workers perform a single lock-free `try_send` into the dedicated
    /// background capture worker (`capture_tx`), which handles `CaptureIndex`
    /// insertion (unredacted in RAM so `redact: false` works), broadcast to
    /// in-process subscribers (`request_tx`), header redaction for UI/disk,
    /// SQLite persistence, and coalesced Tauri IPC emission.
    pub fn emit_request_event_owned(self: &Arc<Self>, event: CapturedRequestEvent) {
        if !self.queue_capture_job(CaptureJob::Event(Box::new(event))) {
            self.record_drop();
        }
    }

    /// Report that a request ended without a response, e.g. because the client
    /// went away. Does nothing if its outcome is already known.
    pub fn emit_request_cancelled(self: &Arc<Self>, id: String, duration_ms: u64) {
        if !self.queue_capture_job(CaptureJob::Cancelled { id, duration_ms }) {
            self.record_drop();
        }
    }

    fn queue_capture_job(self: &Arc<Self>, job: CaptureJob) -> bool {
        let generation = self.current_clear_generation();
        match self.ensure_capture_worker().try_send((generation, job)) {
            Ok(()) => true,
            Err(e) => {
                if matches!(e, mpsc::error::TrySendError::Closed(_)) {
                    tracing::error!("Capture worker queue closed; cannot ingest request event");
                }
                false
            }
        }
    }

    fn ensure_capture_worker(self: &Arc<Self>) -> &mpsc::Sender<(u64, CaptureJob)> {
        self.capture_tx.get_or_init(|| {
            let (tx, mut rx) = mpsc::channel::<(u64, CaptureJob)>(8192);
            let this = self.clone();
            tokio::spawn(async move {
                while let Some((generation, job)) = rx.recv().await {
                    if generation < this.current_clear_generation() {
                        continue;
                    }

                    let mut event = match job {
                        CaptureJob::Event(event) => *event,
                        CaptureJob::Cancelled { id, duration_ms } => {
                            match this.capture_index.get(&id) {
                                Some(data) if data.duration_ms.is_none() && data.error.is_none() => {
                                    CapturedRequestEvent {
                                        id,
                                        event_type: RequestEventType::Error,
                                        data: CapturedRequestData {
                                            duration_ms: Some(duration_ms),
                                            error: Some("Client closed the connection".to_string()),
                                            ..data
                                        },
                                    }
                                }
                                _ => continue,
                            }
                        }
                        CaptureJob::Body(body) => {
                            if this
                                .ensure_persist_worker()
                                .try_send((generation, PersistJob::Body(body)))
                                .is_err()
                            {
                                this.record_drop();
                            }
                            continue;
                        }
                    };

                    // Store unredacted metadata in RAM so authorized API/MCP
                    // reads (`redact: false`) and Replay imports see real
                    // headers, while UI IPC and disk persistence stay masked.
                    this.capture_index.record(event.data.clone());

                    if this.request_tx.receiver_count() > 0
                        && this.request_tx.send(event.clone()).is_err()
                    {
                        this.record_drop();
                    }

                    let need_persist = this.is_persistence_enabled();
                    let need_ipc = this.app_handle.is_some();
                    if !need_persist && !need_ipc {
                        continue;
                    }

                    // Redact sensitive headers once before dispatching to UI / SQLite.
                    redact_capture_headers(&mut event.data);

                    if need_persist
                        && this
                            .ensure_persist_worker()
                            .try_send((generation, PersistJob::Request(Box::new(event.data.clone()))))
                            .is_err()
                    {
                        this.record_drop();
                    }

                    if need_ipc {
                        if let Err(e) = this.ensure_emit_worker().try_send((generation, event)) {
                            this.record_drop();
                            if matches!(e, mpsc::error::TrySendError::Closed(_)) {
                                tracing::error!(
                                    "Emit worker queue closed; cannot emit request event"
                                );
                            }
                        }
                    }
                }
            });
            tx
        })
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
                    if let Some(ref app_handle) = this.app_handle {
                        if batch.len() == 1 {
                            if let Err(e) = app_handle.emit("proxy:request", &batch[0]) {
                                tracing::warn!("Failed to emit request event: {}", e);
                            }
                        } else if let Err(e) = app_handle.emit("proxy:request-batch", &batch) {
                            tracing::warn!("Failed to emit request event batch: {}", e);
                        }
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
                            PersistJob::Request(req) => req_batch.push((gen, *req)),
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
                        let valid_reqs: Vec<CapturedRequestData> = req_batch
                            .drain(..)
                            .filter(|(gen, _)| {
                                *gen >= active_gen && this.current_clear_generation() == active_gen
                            })
                            .map(|(_, req)| req)
                            .collect();
                        if !valid_reqs.is_empty() {
                            if let Err(e) = this.persist_requests_batch(&valid_reqs).await {
                                tracing::warn!("Failed to persist captured requests: {}", e);
                            }
                        }
                    }

                    if !body_batch.is_empty() {
                        let valid_bodies: Vec<(String, bytes::Bytes, bool)> = body_batch
                            .drain(..)
                            .filter(|(gen, _)| {
                                *gen >= active_gen && this.current_clear_generation() == active_gen
                            })
                            .map(|(_, job)| (job.request_id, job.body, job.is_request))
                            .collect();
                        if !valid_bodies.is_empty() {
                            if let Err(e) = this.persist_bodies_batch(&valid_bodies).await {
                                tracing::warn!("Failed to persist bodies batch: {}", e);
                            }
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

        // Goes through the capture worker to stay behind the request's own
        // events: a body can only be stored once its request has been.
        if !self.queue_capture_job(CaptureJob::Body(BodyPersistJob {
            request_id,
            body,
            is_request,
            _permit: permit,
        })) {
            self.record_drop();
        }
    }

    async fn persist_bodies_batch(
        &self,
        bodies: &[(String, bytes::Bytes, bool)],
    ) -> crate::error::Result<()> {
        let storage = self.get_captured_storage().await?;
        storage.save_bodies_batch(bodies).await?;
        Ok(())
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
        self.debug_port.store(port, Ordering::Relaxed);

        // Emit event to frontend
        self.emit_ui("debug:server_started", port);

        Ok(())
    }

    /// Stop the debug server
    pub async fn stop_debug_server(&self) {
        let mut server_guard = self.debug_server.write().await;

        if let Some(server) = server_guard.take() {
            server.stop().await;
        }
        self.debug_port.store(9229, Ordering::Relaxed);

        self.emit_ui("debug:server_stopped", ());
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

    /// Port used by debug:// script injection (lock-free `AtomicU16` read).
    #[inline]
    pub fn debug_port_fast(&self) -> u16 {
        self.debug_port.load(Ordering::Relaxed)
    }

    /// Async-compatible wrapper kept for call sites awaiting debug port.
    pub async fn debug_port_for_injection(&self) -> u16 {
        self.debug_port_fast()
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

    /// Send a live Chrome DevTools Protocol command to a connected debug session.
    pub async fn send_debug_cdp_command(
        &self,
        session_id: &str,
        method: &str,
        params: serde_json::Value,
        timeout_ms: u64,
    ) -> Result<serde_json::Value, String> {
        let server = {
            let guard = self.debug_server.read().await;
            guard.clone()
        }
        .ok_or_else(|| "Debug server is not running".to_string())?;
        server
            .send_cdp_command(session_id, method, params, timeout_ms)
            .await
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
            let this = self.clone();
            tokio::spawn(async move {
                while let Some(event) = rx.recv().await {
                    match event {
                        StreamUiEvent::Message(event) => {
                            this.stream_index.record_message(&event);
                            if this.stream_broadcast_tx.receiver_count() > 0 {
                                let _ = this.stream_broadcast_tx.send(event.clone());
                            }
                            if let Some(ref app_handle) = this.app_handle {
                                if let Err(e) = app_handle.emit("proxy:stream-message", &event) {
                                    tracing::warn!("Failed to emit stream message event: {}", e);
                                }
                            }
                        }
                        StreamUiEvent::Ended(event) => {
                            this.stream_index.record_ended(&event);
                            if let Some(ref app_handle) = this.app_handle {
                                if let Err(e) = app_handle.emit("proxy:stream-ended", &event) {
                                    tracing::warn!("Failed to emit stream ended event: {}", e);
                                }
                            }
                        }
                    }
                }
            });
            tx
        })
    }
}

/// Work for the background capture worker, processed in order.
enum CaptureJob {
    Event(Box<CapturedRequestEvent>),
    /// The request ended without an outcome being reported.
    Cancelled { id: String, duration_ms: u64 },
    Body(BodyPersistJob),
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

/// Per-phase request latency breakdown (in milliseconds with sub-ms precision),
/// consumed directly by the Capture `TimingWaterfall` UI and agent diagnostics.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestTiming {
    /// Time spent evaluating rules (ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_match_ms: Option<f64>,
    /// Upstream DNS + TCP + TLS connection setup time (ms). `0` when reused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connect_ms: Option<f64>,
    /// Upstream Time-To-First-Byte after dispatch (ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<f64>,
    /// Response body streaming / receive duration (ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receive_ms: Option<f64>,
    /// End-to-end proxy request duration (ms).
    pub total_ms: f64,
    /// Whether an existing pooled upstream connection was reused.
    pub connection_reused: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<RequestTiming>,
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
