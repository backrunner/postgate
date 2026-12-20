use crate::state::AppState;
use bytes::{Bytes, BytesMut};
use dashmap::DashMap;
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

/// Maximum body size to capture (10MB)
pub const MAX_BODY_SIZE: usize = 10 * 1024 * 1024;

/// Maximum decompressed body size (32MB) to protect against zip bombs when
/// decoding upstream `gzip` / `deflate` / `br` / `zstd` payloads for body
/// rewriting, debug injection, and UI / MCP inspection.
pub const MAX_DECOMPRESSED_BODY_SIZE: usize = 32 * 1024 * 1024;

/// Upper bound on speculative pre-allocation derived from `Content-Length`
/// hints so a malicious/inflated header can't force a giant eager allocation.
const MAX_PREALLOC_HINT: usize = 512 * 1024;

/// Zero-copy-on-single-chunk body accumulator.
///
/// Most API/HTML/JSON payloads arrive in a single HTTP frame. Storing that
/// first `Bytes` directly avoids allocating a `BytesMut` and copying the chunk;
/// only when a second chunk arrives do we allocate (pre-sized using any
/// `Content-Length` hint) and concatenate.
pub(crate) struct BoundedBodyAccumulator {
    state: AccumState,
    max_capture: usize,
    size_hint: usize,
    truncated: bool,
}

enum AccumState {
    Empty,
    Single(Bytes),
    Multi(BytesMut),
}

impl BoundedBodyAccumulator {
    pub fn new(max_capture: usize, size_hint: usize) -> Self {
        Self {
            state: AccumState::Empty,
            max_capture,
            size_hint: size_hint.min(max_capture).min(MAX_PREALLOC_HINT),
            truncated: false,
        }
    }

    #[inline]
    pub fn push_bytes(&mut self, chunk: &Bytes) {
        if chunk.is_empty() {
            return;
        }
        match &mut self.state {
            AccumState::Empty => {
                if chunk.len() <= self.max_capture {
                    self.state = AccumState::Single(chunk.clone());
                } else {
                    self.state = AccumState::Single(chunk.slice(..self.max_capture));
                    self.truncated = true;
                }
            }
            AccumState::Single(first) => {
                let captured = first.len();
                if captured >= self.max_capture {
                    self.truncated = true;
                    return;
                }
                let remaining = self.max_capture - captured;
                let to_copy = chunk.len().min(remaining);
                if chunk.len() > remaining {
                    self.truncated = true;
                }
                let cap = self.size_hint.max(captured + to_copy);
                let mut buf = BytesMut::with_capacity(cap);
                buf.extend_from_slice(first);
                buf.extend_from_slice(&chunk[..to_copy]);
                self.state = AccumState::Multi(buf);
            }
            AccumState::Multi(buf) => {
                if buf.len() >= self.max_capture {
                    self.truncated = true;
                    return;
                }
                let remaining = self.max_capture - buf.len();
                if chunk.len() <= remaining {
                    buf.extend_from_slice(chunk);
                } else {
                    buf.extend_from_slice(&chunk[..remaining]);
                    self.truncated = true;
                }
            }
        }
    }

    #[inline]
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn take_bytes(&mut self) -> Bytes {
        match std::mem::replace(&mut self.state, AccumState::Empty) {
            AccumState::Empty => Bytes::new(),
            AccumState::Single(bytes) => bytes,
            AccumState::Multi(buf) => buf.freeze(),
        }
    }
}

/// Default byte budget for the in-memory body cache (500 MB, split between
/// request and response maps via `maybe_evict`). Chosen to sit comfortably
/// under typical desktop RAM headroom while still holding minutes of
/// realistic capture: ~500 KB/response × 1000 entries = 500 MB.
///
/// Compare to the previous cap: 10,000 entries × up to 10 MB each = 100 GB
/// worst-case before eviction ever triggered.
pub const DEFAULT_BODY_BUDGET_BYTES: usize = 500 * 1024 * 1024;
/// Default hard cap on entry count — still useful as a belt-and-braces for
/// pathological flows of many tiny responses.
pub const DEFAULT_MAX_ENTRIES: usize = 20_000;

/// Captured body data with metadata
#[derive(Debug, Clone)]
pub struct CapturedBody {
    pub data: Bytes,
    pub size: usize,
    pub truncated: bool,
}

impl CapturedBody {
    pub fn empty() -> Self {
        Self {
            data: Bytes::new(),
            size: 0,
            truncated: false,
        }
    }

    pub fn new(data: Bytes, truncated: bool) -> Self {
        let size = data.len();
        Self {
            data,
            size,
            truncated,
        }
    }

    /// Return the bounded slice retained by capture/persistence. `data` may
    /// contain the complete buffered payload because the proxy must never
    /// truncate bytes merely to enforce a UI storage limit.
    pub fn capture_bytes(&self) -> Bytes {
        capture_bytes(&self.data)
    }
}

pub fn capture_bytes(data: &Bytes) -> Bytes {
    data.slice(..data.len().min(MAX_BODY_SIZE))
}

fn read_bounded<R: std::io::Read>(reader: R, max_output_bytes: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    let limit = (max_output_bytes as u64).saturating_add(1);
    reader.take(limit).read_to_end(&mut out)?;
    if out.len() > max_output_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decompressed payload exceeds maximum allowed size",
        ));
    }
    Ok(out)
}

fn decompress_single_encoding(
    input: &[u8],
    encoding: &str,
    max_output_bytes: usize,
) -> Option<Vec<u8>> {
    match encoding {
        "" | "identity" => None,
        "gzip" | "x-gzip" => {
            read_bounded(flate2::read::GzDecoder::new(input), max_output_bytes).ok()
        }
        "deflate" => {
            // RFC 9110 specifies zlib-wrapped deflate, while some legacy servers
            // emit raw RFC 1951 deflate streams; accept both seamlessly.
            read_bounded(flate2::read::ZlibDecoder::new(input), max_output_bytes)
                .or_else(|_| {
                    read_bounded(flate2::read::DeflateDecoder::new(input), max_output_bytes)
                })
                .ok()
        }
        "br" => {
            read_bounded(brotli::Decompressor::new(input, 4096), max_output_bytes).ok()
        }
        "zstd" => zstd::stream::read::Decoder::new(input)
            .ok()
            .and_then(|dec| read_bounded(dec, max_output_bytes).ok()),
        _ => None,
    }
}

/// Decompress `data` according to an HTTP `Content-Encoding` header value
/// (`gzip`, `x-gzip`, `deflate`, `br`, `zstd`, or comma-separated chains),
/// bounded to `max_output_bytes` to prevent zip-bomb memory exhaustion.
///
/// Returns `Some(decoded_bytes)` only when at least one non-identity encoding
/// was present and successfully decoded within `max_output_bytes`; returns
/// `None` if uncompressed, unknown encoding, truncated/corrupt, or oversized.
pub fn decompress_body_bounded(
    data: &Bytes,
    content_encoding: Option<&str>,
    max_output_bytes: usize,
) -> Option<Bytes> {
    let raw_ce = content_encoding?.trim();
    if raw_ce.is_empty() || raw_ce.eq_ignore_ascii_case("identity") {
        return None;
    }

    let encodings: Vec<String> = raw_ce
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "identity")
        .collect();
    if encodings.is_empty() {
        return None;
    }
    if data.is_empty() {
        return Some(Bytes::new());
    }

    let mut current: Option<Vec<u8>> = None;
    // RFC 9110 §8.4: multiple content-codings are decoded in reverse order.
    for enc in encodings.iter().rev() {
        let slice: &[u8] = current.as_deref().unwrap_or(data.as_ref());
        current = Some(decompress_single_encoding(slice, enc, max_output_bytes)?);
    }

    current.map(Bytes::from)
}

/// Collect a complete body for forwarding while recording whether it exceeds
/// the capture limit. Callers must not use the limit to alter proxied bytes.
pub async fn collect_body(body: Incoming, max_size: usize) -> Result<CapturedBody, hyper::Error> {
    let hint = body
        .size_hint()
        .lower()
        .min(MAX_PREALLOC_HINT as u64) as usize;
    let mut single: Option<Bytes> = None;
    let mut multi: Option<BytesMut> = None;
    let mut truncated = false;
    let mut total_size = 0usize;

    let mut body = body;

    while let Some(frame) = body.frame().await {
        let frame = frame?;
        if let Ok(chunk) = frame.into_data() {
            if chunk.is_empty() {
                continue;
            }
            total_size += chunk.len();
            if total_size > max_size {
                truncated = true;
            }
            if let Some(buf) = multi.as_mut() {
                buf.extend_from_slice(&chunk);
            } else if let Some(first) = single.take() {
                let mut buf = BytesMut::with_capacity(hint.max(first.len() + chunk.len()));
                buf.extend_from_slice(&first);
                buf.extend_from_slice(&chunk);
                multi = Some(buf);
            } else {
                single = Some(chunk);
            }
        }
    }

    let data = if let Some(buf) = multi {
        buf.freeze()
    } else {
        single.unwrap_or_default()
    };

    Ok(CapturedBody {
        data,
        size: total_size,
        truncated,
    })
}

/// Drain an incoming body but retain at most `max_size` bytes. This is for
/// auxiliary resources that are themselves bounded, never for client or
/// upstream payloads that must be forwarded byte-for-byte.
pub async fn collect_body_limited(
    body: Incoming,
    max_size: usize,
) -> Result<CapturedBody, hyper::Error> {
    let hint = body.size_hint().lower().min(max_size as u64) as usize;
    let mut accum = BoundedBodyAccumulator::new(max_size, hint);
    let mut total_size = 0usize;
    let mut body = body;

    while let Some(frame) = body.frame().await {
        let frame = frame?;
        if let Ok(chunk) = frame.into_data() {
            total_size += chunk.len();
            accum.push_bytes(&chunk);
        }
    }

    Ok(CapturedBody {
        data: accum.take_bytes(),
        size: total_size,
        truncated: total_size > max_size,
    })
}

/// Streams an unmodified client request upstream while retaining only the
/// bounded capture prefix. This removes the full-body buffering cost from
/// the common case where no request rule needs body bytes.
pub struct RequestCapturingBody {
    inner: Incoming,
    request_id: String,
    app_state: Arc<AppState>,
    body_storage: Arc<BodyStorage>,
    accum: BoundedBodyAccumulator,
    transferred: Arc<AtomicU64>,
    capture: bool,
    ended: bool,
}

impl RequestCapturingBody {
    pub fn new(
        inner: Incoming,
        request_id: String,
        app_state: Arc<AppState>,
        body_storage: Arc<BodyStorage>,
        transferred: Arc<AtomicU64>,
        capture: bool,
    ) -> Self {
        let hint = inner.size_hint().lower().min(MAX_BODY_SIZE as u64) as usize;
        Self {
            inner,
            request_id,
            app_state,
            body_storage,
            accum: BoundedBodyAccumulator::new(MAX_BODY_SIZE, hint),
            transferred,
            capture,
            ended: false,
        }
    }

    fn finish(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        if !self.capture {
            return;
        }

        let transferred = self.transferred.load(Ordering::Relaxed) as usize;
        if transferred == 0 {
            // Skip storing/persisting empty bodies (e.g. GET/HEAD/DELETE) so
            // they don't consume BodyStorage slots or trigger SQLite UPDATEs.
            return;
        }

        let collected = self.accum.take_bytes();
        let stored = CapturedBody {
            data: collected.clone(),
            size: transferred,
            truncated: transferred > collected.len() || self.accum.is_truncated(),
        };
        // BodyStorage is DashMap + O(1) FIFO eviction — store directly without
        // spawning a per-request Tokio task.
        self.body_storage
            .store_request_body_sync(&self.request_id, stored);
        self.app_state
            .persist_body(self.request_id.clone(), collected, true);
    }
}

impl Body for RequestCapturingBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Self::Data>, Self::Error>>> {
        match Pin::new(&mut self.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    self.transferred
                        .fetch_add(data.len() as u64, Ordering::Relaxed);
                    if self.capture {
                        self.accum.push_bytes(data);
                    }
                }
                if self.inner.is_end_stream() {
                    self.finish();
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                self.finish();
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                self.finish();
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

impl Drop for RequestCapturingBody {
    fn drop(&mut self) {
        self.finish();
    }
}

struct BodyIndex {
    /// FIFO insertion order `(seq, is_request, key)` enabling O(1) eviction.
    order: VecDeque<(u64, bool, String)>,
    next_seq: u64,
    total_entries: usize,
    total_bytes: usize,
}

/// Body storage for captured requests.
///
/// Backed by `DashMap` for lock-free concurrent reads and an atomic
/// `Mutex<BodyIndex>` coordinating sequence allocation, accounting, FIFO
/// eviction, `remove`, and `clear` so counters can never underflow or drift.
pub struct BodyStorage {
    request_bodies: Arc<DashMap<String, (u64, CapturedBody)>>,
    response_bodies: Arc<DashMap<String, (u64, CapturedBody)>>,
    index: Mutex<BodyIndex>,
    max_entries: usize,
    /// Lock-free mirror of `index.total_bytes` for diagnostic reads.
    total_bytes: AtomicUsize,
    max_total_bytes: usize,
}

impl BodyStorage {
    pub fn new(max_entries: usize) -> Self {
        Self::with_limits(max_entries, DEFAULT_BODY_BUDGET_BYTES)
    }

    pub fn with_limits(max_entries: usize, max_total_bytes: usize) -> Self {
        Self {
            request_bodies: Arc::new(DashMap::new()),
            response_bodies: Arc::new(DashMap::new()),
            index: Mutex::new(BodyIndex {
                order: VecDeque::with_capacity(max_entries.min(4096)),
                next_seq: 0,
                total_entries: 0,
                total_bytes: 0,
            }),
            max_entries,
            total_bytes: AtomicUsize::new(0),
            max_total_bytes,
        }
    }

    /// Current live bytes across both request + response maps.
    pub fn current_bytes(&self) -> usize {
        self.total_bytes.load(Ordering::Relaxed)
    }

    /// Insert a body under a fresh sequence number and, if necessary, evict
    /// older entries to stay within both the entry and byte budgets.
    ///
    /// Lock ordering is strictly `self.index` -> `DashMap` shard lock across
    /// `insert`, `remove`, and `clear`, guaranteeing zero deadlocks and exact
    /// byte/entry accounting under concurrent traffic and UI clears.
    fn insert(&self, is_request: bool, id: &str, body: CapturedBody) {
        let map = if is_request {
            &self.request_bodies
        } else {
            &self.response_bodies
        };
        let body = CapturedBody {
            data: body.capture_bytes(),
            size: body.size,
            truncated: body.truncated || body.data.len() > MAX_BODY_SIZE,
        };
        let new_size = body.data.len();
        let key = id.to_string();

        let mut evicted_bodies: Vec<CapturedBody> = Vec::new();
        {
            let mut idx = self.index.lock();
            let seq = idx.next_seq;
            idx.next_seq = idx.next_seq.wrapping_add(1);

            if let Some((_, old)) = map.insert(key.clone(), (seq, body)) {
                idx.total_bytes = idx
                    .total_bytes
                    .saturating_sub(old.data.len())
                    .saturating_add(new_size);
                evicted_bodies.push(old);
            } else {
                idx.total_entries = idx.total_entries.saturating_add(1);
                idx.total_bytes = idx.total_bytes.saturating_add(new_size);
            }
            idx.order.push_back((seq, is_request, key));

            while idx.total_entries > self.max_entries || idx.total_bytes > self.max_total_bytes {
                let Some((ev_seq, ev_req, ev_key)) = idx.order.pop_front() else {
                    idx.total_entries = self.request_bodies.len() + self.response_bodies.len();
                    if idx.total_entries == 0 {
                        idx.total_bytes = 0;
                    }
                    break;
                };
                let ev_map = if ev_req {
                    &self.request_bodies
                } else {
                    &self.response_bodies
                };
                if let Some((_, (_, evicted))) =
                    ev_map.remove_if(&ev_key, |_, (entry_seq, _)| *entry_seq == ev_seq)
                {
                    idx.total_bytes = idx.total_bytes.saturating_sub(evicted.data.len());
                    idx.total_entries = idx.total_entries.saturating_sub(1);
                    evicted_bodies.push(evicted);
                }
            }

            self.total_bytes.store(idx.total_bytes, Ordering::Relaxed);
        }
        // Deallocate multi-MB evicted buffers outside `self.index` mutex.
        drop(evicted_bodies);
    }

    pub fn store_request_body_sync(&self, id: &str, body: CapturedBody) {
        self.insert(true, id, body);
    }

    pub fn store_response_body_sync(&self, id: &str, body: CapturedBody) {
        self.insert(false, id, body);
    }

    pub async fn store_request_body(&self, id: &str, body: CapturedBody) {
        self.store_request_body_sync(id, body);
    }

    pub async fn store_response_body(&self, id: &str, body: CapturedBody) {
        self.store_response_body_sync(id, body);
    }

    pub async fn get_request_body(&self, id: &str) -> Option<CapturedBody> {
        self.request_bodies.get(id).map(|e| e.value().1.clone())
    }

    pub async fn get_response_body(&self, id: &str) -> Option<CapturedBody> {
        self.response_bodies.get(id).map(|e| e.value().1.clone())
    }

    pub async fn remove(&self, id: &str) {
        let mut idx = self.index.lock();
        if let Some((_, (_, body))) = self.request_bodies.remove(id) {
            idx.total_bytes = idx.total_bytes.saturating_sub(body.data.len());
            idx.total_entries = idx.total_entries.saturating_sub(1);
        }
        if let Some((_, (_, body))) = self.response_bodies.remove(id) {
            idx.total_bytes = idx.total_bytes.saturating_sub(body.data.len());
            idx.total_entries = idx.total_entries.saturating_sub(1);
        }
        self.total_bytes.store(idx.total_bytes, Ordering::Relaxed);
    }

    pub async fn clear(&self) {
        let mut idx = self.index.lock();
        self.request_bodies.clear();
        self.response_bodies.clear();
        idx.order.clear();
        idx.total_entries = 0;
        idx.total_bytes = 0;
        self.total_bytes.store(0, Ordering::Relaxed);
    }
}

impl Default for BodyStorage {
    fn default() -> Self {
        Self::with_limits(DEFAULT_MAX_ENTRIES, DEFAULT_BODY_BUDGET_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper::{Request, Response};
    use hyper_util::rt::TokioIo;
    use std::convert::Infallible;
    use std::sync::Mutex;
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    async fn storage_caps_capture_without_changing_total_size() {
        let storage = BodyStorage::with_limits(4, MAX_BODY_SIZE * 2);
        let full = Bytes::from(vec![b'x'; MAX_BODY_SIZE + 32]);
        storage
            .store_request_body(
                "large",
                CapturedBody {
                    data: full,
                    size: MAX_BODY_SIZE + 32,
                    truncated: true,
                },
            )
            .await;

        let stored = storage.get_request_body("large").await.unwrap();
        assert_eq!(stored.data.len(), MAX_BODY_SIZE);
        assert_eq!(stored.size, MAX_BODY_SIZE + 32);
        assert!(stored.truncated);
    }

    #[tokio::test]
    async fn collect_body_keeps_forwarding_bytes_beyond_capture_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let service = service_fn(move |request: Request<Incoming>| {
                let tx = tx.clone();
                async move {
                    let body = collect_body(request.into_body(), 4).await.unwrap();
                    if let Some(tx) = tx.lock().unwrap().take() {
                        let _ = tx.send(body);
                    }
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::new())))
                }
            });
            http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
                .unwrap();
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .unwrap();
        let connection = tokio::spawn(async move { connection.await.unwrap() });
        let request = Request::post("/")
            .body(Full::new(Bytes::from_static(b"abcdefgh")))
            .unwrap();
        let response = sender.send_request(request).await.unwrap();
        let _ = response.into_body().collect().await.unwrap();

        let collected = rx.await.unwrap();
        assert_eq!(collected.data, Bytes::from_static(b"abcdefgh"));
        assert_eq!(collected.size, 8);
        assert!(collected.truncated);

        drop(sender);
        connection.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn body_storage_fifo_eviction_and_overwrite_accounting() {
        let storage = BodyStorage::with_limits(3, 1024);
        storage
            .store_response_body("a", CapturedBody::new(Bytes::from_static(b"1111"), false))
            .await;
        storage
            .store_response_body("b", CapturedBody::new(Bytes::from_static(b"2222"), false))
            .await;
        // Overwrite "a" with a larger payload — should refresh its seq and adjust total_bytes.
        storage
            .store_response_body(
                "a",
                CapturedBody::new(Bytes::from_static(b"aaaaaaaa"), false),
            )
            .await;
        assert_eq!(storage.current_bytes(), 12);

        storage
            .store_response_body("c", CapturedBody::new(Bytes::from_static(b"3333"), false))
            .await;
        storage
            .store_response_body("d", CapturedBody::new(Bytes::from_static(b"4444"), false))
            .await;

        // "b" was oldest active entry (since "a" was refreshed), so "b" should be evicted,
        // while refreshed "a" and newer "c", "d" remain.
        assert!(storage.get_response_body("b").await.is_none());
        assert_eq!(
            storage.get_response_body("a").await.unwrap().data,
            Bytes::from_static(b"aaaaaaaa")
        );
        assert!(storage.get_response_body("c").await.is_some());
        assert!(storage.get_response_body("d").await.is_some());
        assert_eq!(storage.current_bytes(), 16);

        storage.clear().await;
        assert_eq!(storage.current_bytes(), 0);
    }

    #[test]
    fn bounded_accumulator_single_chunk_and_truncation() {
        let mut single = BoundedBodyAccumulator::new(16, 5);
        let original = Bytes::from_static(b"hello");
        single.push_bytes(&original);
        assert!(!single.is_truncated());
        let out = single.take_bytes();
        assert_eq!(out, original);
        // Zero-copy pointer reuse for single-chunk payloads
        assert_eq!(out.as_ptr(), original.as_ptr());

        let mut multi = BoundedBodyAccumulator::new(6, 10);
        multi.push_bytes(&Bytes::from_static(b"abcd"));
        multi.push_bytes(&Bytes::from_static(b"efgh"));
        assert!(multi.is_truncated());
        assert_eq!(multi.take_bytes(), Bytes::from_static(b"abcdef"));
    }

    #[tokio::test]
    async fn concurrent_insert_remove_and_clear_never_underflows_accounting() {
        let storage = Arc::new(BodyStorage::with_limits(16, 4096));
        let mut tasks = Vec::new();

        for worker in 0..8usize {
            let st = Arc::clone(&storage);
            tasks.push(tokio::spawn(async move {
                for i in 0..200usize {
                    let key = format!("k-{}", (worker + i) % 24);
                    st.store_response_body_sync(
                        &key,
                        CapturedBody::new(Bytes::from_static(b"0123456789abcdef"), false),
                    );
                    if i % 5 == 0 {
                        st.remove(&key).await;
                    }
                    if worker == 0 && i % 25 == 0 {
                        st.clear().await;
                    }
                    assert!(
                        st.current_bytes() <= 4096,
                        "live bytes exceeded budget or underflowed: {}",
                        st.current_bytes()
                    );
                }
            }));
        }

        for t in tasks {
            t.await.unwrap();
        }

        // Insert after heavy concurrent clears must still retain entries normally.
        storage.clear().await;
        storage.store_request_body_sync(
            "post-clear",
            CapturedBody::new(Bytes::from_static(b"alive"), false),
        );
        assert_eq!(storage.current_bytes(), 5);
        assert_eq!(
            storage.get_request_body("post-clear").await.unwrap().data,
            Bytes::from_static(b"alive")
        );
    }

    #[test]
    fn decompresses_gzip_deflate_brotli_zstd_and_blocks_zip_bombs() {
        use std::io::Write;

        let plain = b"<html><head></head><body>Hello Compressed PostGate!</body></html>";

        // 1. gzip
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(plain).unwrap();
        let gz_bytes = Bytes::from(gz.finish().unwrap());
        assert_eq!(
            decompress_body_bounded(&gz_bytes, Some("gzip"), 1024)
                .unwrap()
                .as_ref(),
            plain
        );

        // 2. zlib deflate + raw deflate
        let mut zl = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zl.write_all(plain).unwrap();
        let zl_bytes = Bytes::from(zl.finish().unwrap());
        assert_eq!(
            decompress_body_bounded(&zl_bytes, Some("deflate"), 1024)
                .unwrap()
                .as_ref(),
            plain
        );

        let mut raw_df =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        raw_df.write_all(plain).unwrap();
        let raw_df_bytes = Bytes::from(raw_df.finish().unwrap());
        assert_eq!(
            decompress_body_bounded(&raw_df_bytes, Some("deflate"), 1024)
                .unwrap()
                .as_ref(),
            plain
        );

        // 3. brotli
        let mut br_out = Vec::new();
        {
            let mut br_enc = brotli::CompressorWriter::new(&mut br_out, 4096, 5, 22);
            br_enc.write_all(plain).unwrap();
        }
        let br_bytes = Bytes::from(br_out);
        assert_eq!(
            decompress_body_bounded(&br_bytes, Some("br"), 1024)
                .unwrap()
                .as_ref(),
            plain
        );

        // 4. zstd
        let zstd_bytes = Bytes::from(zstd::stream::encode_all(&plain[..], 3).unwrap());
        assert_eq!(
            decompress_body_bounded(&zstd_bytes, Some("zstd"), 1024)
                .unwrap()
                .as_ref(),
            plain
        );

        // 5. Zip-bomb cap returns None safely instead of overflowing memory
        assert!(decompress_body_bounded(&gz_bytes, Some("gzip"), 16).is_none());
        assert!(decompress_body_bounded(&Bytes::from_static(plain), Some("identity"), 1024).is_none());
    }
}
