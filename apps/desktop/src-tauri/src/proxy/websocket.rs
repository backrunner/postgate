//! WebSocket proxy support with low-latency frame forwarding & bounded capture.
//!
//! Improvements:
//! - Upstream connections use [`CachingDnsResolver::connect_tcp`] (`TCP_NODELAY`,
//!   cached DNS, Happy Eyeballs) and PostGate's shared `rustls` TLS connector
//!   (with session resumption) for `wss://`.
//! - Frames are forwarded to the peer BEFORE capture encoding/emission so frame
//!   capture never adds latency to the wire path.
//! - Binary frame capture payloads are capped to avoid multi-MB base64 stalls.

use crate::error::{PostGateError, Result};
use crate::proxy::body::CapturedBody;
use crate::proxy::chain::{open_tunnel, BoxedStream};
use crate::proxy::dns::{is_loopback_host, CachingDnsResolver, HostOverride, DNS_HOST_OVERRIDE};
use crate::proxy::headers::{headermap_to_flat, strip_h2_forbidden_headers_in_place};
use crate::proxy::tls::{create_h1_tls_connector, parse_server_name};
use crate::proxy::upstream::with_timeout;
use crate::rules::UpstreamProxy;
use crate::state::{
    AppState, CapturedRequestData, CapturedRequestEvent, RequestEventType, StreamDirection,
    StreamEndedEvent, StreamMessage, StreamMessageEvent, StreamMessageType,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderName};
use hyper::{Request, Response, StatusCode};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{
    client_async,
    tungstenite::{
        client::IntoClientRequest,
        handshake::server::create_response_with_body,
        protocol::{Message, Role},
        Error as WsError,
    },
    WebSocketStream,
};
use tokio_util::sync::CancellationToken;

const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Cap base64-captured binary frame preview at 256 KiB so huge binary frames
/// never block forwarding or exhaust capture memory.
const MAX_WS_CAPTURED_FRAME_BYTES: usize = 256 * 1024;

/// How to reach the upstream server of a WebSocket.
pub struct WsUpstream<'a> {
    pub dns: &'a CachingDnsResolver,
    pub host_override: Option<HostOverride>,
    pub proxy: Option<&'a UpstreamProxy>,
    pub timeout_ms: Option<u64>,
    /// Ends the proxied connection when the proxy is stopped.
    pub shutdown: CancellationToken,
}

type WsHandshakeRequest = tokio_tungstenite::tungstenite::handshake::client::Request;

enum WsHandshake {
    Accepted(Box<WebSocketStream<BoxedStream>>, HeaderMap),
    /// The server answered with a regular response, e.g. `401 Unauthorized`.
    Rejected(Response<Bytes>),
}

async fn connect_upstream_ws(
    upstream: &WsUpstream<'_>,
    request: WsHandshakeRequest,
) -> Result<WsHandshake> {
    let uri = request.uri();
    let secure = matches!(uri.scheme_str(), Some("wss" | "https"));
    let host = uri
        .host()
        .ok_or_else(|| PostGateError::Proxy("Missing WS upstream host".into()))?
        .to_string();
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });

    let stream: BoxedStream = match upstream.proxy {
        Some(proxy) => open_tunnel(upstream.dns, proxy, &host, port).await?,
        None => Box::new(
            upstream
                .dns
                .connect_tcp(&host, port, WS_CONNECT_TIMEOUT)
                .await
                .map_err(|e| PostGateError::Proxy(format!("WS TCP connect error: {e}")))?,
        ),
    };

    let stream: BoxedStream = if secure {
        let on_this_machine = is_loopback_host(&host)
            || upstream
                .host_override
                .as_ref()
                .is_some_and(HostOverride::is_loopback);
        let tls = create_h1_tls_connector(on_this_machine)?
            .connect(parse_server_name(&host)?, stream)
            .await
            .map_err(|e| PostGateError::Proxy(format!("WS TLS error: {e}")))?;
        Box::new(tls)
    } else {
        stream
    };

    match client_async(request, stream).await {
        Ok((ws, response)) => Ok(WsHandshake::Accepted(
            Box::new(ws),
            response.headers().clone(),
        )),
        Err(WsError::Http(response)) => {
            let (mut parts, body) = response.into_parts();
            // Only the part of the body that arrived with the head is known,
            // and if it is chunked it still contains the chunk framing.
            let body = match body {
                Some(body) if !parts.headers.contains_key("transfer-encoding") => body.into(),
                _ => Bytes::new(),
            };
            parts.headers.remove("content-length");
            strip_h2_forbidden_headers_in_place(&mut parts.headers);
            Ok(WsHandshake::Rejected(Response::from_parts(parts, body)))
        }
        Err(e) => Err(PostGateError::Proxy(format!("WS connect error: {e}"))),
    }
}

/// Check if a request is a WebSocket upgrade request
pub fn is_websocket_upgrade(headers: &HashMap<String, String>) -> bool {
    let upgrade = headers
        .get("upgrade")
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false);

    let connection = headers
        .get("connection")
        .map(|v| v.to_ascii_lowercase().contains("upgrade"))
        .unwrap_or(false);

    let has_key = headers.contains_key("sec-websocket-key");

    upgrade && connection && has_key
}

/// Build WebSocket URL from request info
pub fn build_ws_url(host: &str, port: u16, path: &str, secure: bool) -> String {
    let scheme = if secure { "wss" } else { "ws" };
    let formatted_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{}]", host)
    } else {
        host.to_string()
    };
    let port_str = if (secure && port == 443) || (!secure && port == 80) {
        String::new()
    } else {
        format!(":{}", port)
    };
    format!("{}://{}{}{}", scheme, formatted_host, port_str, path)
}

/// Metadata needed to represent a WebSocket handshake/stream in the capture UI.
#[derive(Clone)]
pub struct WebSocketCaptureMeta {
    pub request_id: String,
    pub timestamp: i64,
    pub method: String,
    pub url: String,
    pub host: String,
    pub path: String,
    pub request_headers: HashMap<String, String>,
    pub matched_rules: Vec<String>,
    pub tls_version: Option<String>,
    pub remote_addr: Option<String>,
    pub capture: bool,
    /// Filled in once the server has answered.
    pub response_headers: HashMap<String, String>,
}

/// WebSocket proxy handler
pub struct WebSocketProxy {
    connection_id: String,
    app_state: Arc<AppState>,
    capture_meta: Option<WebSocketCaptureMeta>,
    capture: bool,
    message_count: Arc<AtomicU64>,
    total_bytes: Arc<AtomicU64>,
    start_time: std::time::Instant,
}

impl WebSocketProxy {
    pub fn new(connection_id: String, app_state: Arc<AppState>) -> Self {
        Self {
            connection_id,
            app_state,
            capture_meta: None,
            capture: true,
            message_count: Arc::new(AtomicU64::new(0)),
            total_bytes: Arc::new(AtomicU64::new(0)),
            start_time: std::time::Instant::now(),
        }
    }

    pub fn with_capture_meta(mut self, meta: WebSocketCaptureMeta) -> Self {
        self.capture = meta.capture;
        self.capture_meta = Some(meta);
        self
    }

    /// Proxy a WebSocket after hyper has already sent the client handshake.
    pub async fn proxy_after_handshake<S>(
        self,
        client_stream: S,
        server_ws: WebSocketStream<BoxedStream>,
        shutdown: CancellationToken,
    ) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let client_ws = WebSocketStream::from_raw_socket(client_stream, Role::Server, None).await;
        self.proxy_streams(client_ws, server_ws, shutdown).await
    }

    async fn proxy_streams<C, S>(
        self,
        client_ws: WebSocketStream<C>,
        server_ws: WebSocketStream<S>,
        shutdown: CancellationToken,
    ) -> Result<()>
    where
        C: AsyncRead + AsyncWrite + Unpin + Send + 'static,
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (client_write, client_read) = client_ws.split();
        let (server_write, server_read) = server_ws.split();

        let conn_id_1 = self.connection_id.clone();
        let conn_id_2 = self.connection_id.clone();
        let app_state_1 = self.app_state.clone();
        let app_state_2 = self.app_state.clone();
        let msg_count_1 = self.message_count.clone();
        let msg_count_2 = self.message_count.clone();
        let bytes_1 = self.total_bytes.clone();
        let bytes_2 = self.total_bytes.clone();
        let capture = self.capture;

        let mut client_to_server = tokio::spawn(async move {
            Self::forward_frames(
                client_read,
                server_write,
                &conn_id_1,
                StreamDirection::Outbound,
                app_state_1,
                msg_count_1,
                bytes_1,
                capture,
            )
            .await
        });

        let capture = self.capture;

        let mut server_to_client = tokio::spawn(async move {
            Self::forward_frames(
                server_read,
                client_write,
                &conn_id_2,
                StreamDirection::Inbound,
                app_state_2,
                msg_count_2,
                bytes_2,
                capture,
            )
            .await
        });

        let close_reason = tokio::select! {
            result = &mut client_to_server => {
                server_to_client.abort();
                match result {
                    Ok(Ok(reason)) => reason,
                    Ok(Err(e)) => Some(format!("Client error: {}", e)),
                    Err(e) => Some(format!("Task error: {}", e)),
                }
            }
            result = &mut server_to_client => {
                client_to_server.abort();
                match result {
                    Ok(Ok(reason)) => reason,
                    Ok(Err(e)) => Some(format!("Server error: {}", e)),
                    Err(e) => Some(format!("Task error: {}", e)),
                }
            }
            _ = shutdown.cancelled() => {
                client_to_server.abort();
                server_to_client.abort();
                Some("Proxy stopped".to_string())
            }
        };

        let message_count = self.message_count.load(Ordering::Relaxed);
        let total_bytes = self.total_bytes.load(Ordering::Relaxed);
        let duration_ms = self.start_time.elapsed().as_millis() as u64;

        if self.capture {
            self.app_state.emit_stream_ended(&StreamEndedEvent {
                connection_id: self.connection_id.clone(),
                message_count,
                total_bytes,
                duration_ms,
                close_reason,
            });

            if let Some(meta) = self.capture_meta {
                self.app_state.emit_request_event_owned(CapturedRequestEvent {
                    id: meta.request_id.clone(),
                    event_type: RequestEventType::Completed,
                    data: CapturedRequestData {
                        id: meta.request_id,
                        timestamp: meta.timestamp,
                        method: meta.method,
                        url: meta.url,
                        host: meta.host,
                        path: meta.path,
                        request_headers: Some(meta.request_headers),
                        response_status: Some(StatusCode::SWITCHING_PROTOCOLS.as_u16()),
                        response_headers: Some(meta.response_headers),
                        duration_ms: Some(duration_ms),
                        matched_rules: meta.matched_rules,
                        protocol: "websocket".to_string(),
                        request_size: 0,
                        response_size: Some(total_bytes),
                        tls_version: meta.tls_version,
                        remote_addr: meta.remote_addr,
                        ..Default::default()
                    },
                });
            }
        }

        Ok(())
    }

    /// Forward WebSocket frames between connections with wire-first dispatch:
    /// forward the frame BEFORE encoding/emitting capture metadata.
    #[allow(clippy::too_many_arguments)]
    async fn forward_frames<R, W>(
        mut read: R,
        mut write: W,
        connection_id: &str,
        direction: StreamDirection,
        app_state: Arc<AppState>,
        message_count: Arc<AtomicU64>,
        total_bytes: Arc<AtomicU64>,
        capture: bool,
    ) -> std::result::Result<Option<String>, String>
    where
        R: StreamExt<Item = std::result::Result<Message, WsError>> + Unpin,
        W: SinkExt<Message, Error = WsError> + Unpin,
    {
        let mut close_reason = None;

        while let Some(message_result) = read.next().await {
            let msg = match message_result {
                Ok(m) => m,
                Err(e) => {
                    tracing::debug!("WS read error: {}", e);
                    return Err(e.to_string());
                }
            };

            if !capture {
                if let Err(e) = write.send(msg).await {
                    tracing::debug!("WS write error: {}", e);
                    return Err(e.to_string());
                }
                continue;
            }

            // Snapshot minimal lightweight references before moving `msg` onto the wire
            // (for `Text` / `Binary` / `Ping` / `Pong`, cloning the inner `Utf8Bytes` or
            // `Bytes` is an O(1) atomic refcount bump — zero payload copy!).
            let captured_frame = match &msg {
                Message::Text(text) => Some((
                    StreamMessageType::WsText,
                    CapturedWsPayload::Text(text.len(), text.clone()),
                )),
                Message::Binary(data) => Some((
                    StreamMessageType::WsBinary,
                    CapturedWsPayload::Binary(data.len(), data.clone()),
                )),
                Message::Ping(data) => Some((
                    StreamMessageType::WsPing,
                    CapturedWsPayload::Binary(data.len(), data.clone()),
                )),
                Message::Pong(data) => Some((
                    StreamMessageType::WsPong,
                    CapturedWsPayload::Binary(data.len(), data.clone()),
                )),
                Message::Close(frame) => {
                    let reason = frame
                        .as_ref()
                        .map(|f| format!("{}: {}", f.code, f.reason))
                        .unwrap_or_else(|| "Normal close".to_string());
                    close_reason = Some(reason.clone());
                    Some((StreamMessageType::WsClose, CapturedWsPayload::Close(reason)))
                }
                Message::Frame(_) => None,
            };

            // 1. Forward to peer FIRST (zero capture latency on the wire!)
            if let Err(e) = write.send(msg).await {
                tracing::debug!("WS write error: {}", e);
                return Err(e.to_string());
            }

            // 2. Encode & emit capture event AFTER forwarding
            if let Some((msg_type, payload)) = captured_frame {
                let (data, is_base64, size) = match payload {
                    CapturedWsPayload::Text(len, text) => {
                        let s = if len <= MAX_WS_CAPTURED_FRAME_BYTES {
                            text.to_string()
                        } else {
                            let mut end = MAX_WS_CAPTURED_FRAME_BYTES;
                            let raw = text.as_str();
                            while end > 0 && !raw.is_char_boundary(end) {
                                end -= 1;
                            }
                            raw[..end].to_string()
                        };
                        (s, false, len)
                    }
                    CapturedWsPayload::Binary(len, bytes) => {
                        let slice = &bytes[..len.min(MAX_WS_CAPTURED_FRAME_BYTES)];
                        (
                            base64::Engine::encode(
                                &base64::engine::general_purpose::STANDARD,
                                slice,
                            ),
                            true,
                            len,
                        )
                    }
                    CapturedWsPayload::Close(reason) => (reason, false, 0),
                };

                message_count.fetch_add(1, Ordering::Relaxed);
                total_bytes.fetch_add(size as u64, Ordering::Relaxed);

                let stream_msg = StreamMessage {
                    id: uuid::Uuid::new_v4().to_string(),
                    timestamp: chrono::Utc::now().timestamp_millis(),
                    direction: direction.clone(),
                    message_type: msg_type,
                    data,
                    is_base64,
                    size,
                };

                app_state.emit_stream_message(&StreamMessageEvent {
                    connection_id: connection_id.to_string(),
                    message: stream_msg,
                });
            }
        }

        Ok(close_reason)
    }
}

enum CapturedWsPayload {
    Text(usize, tokio_tungstenite::tungstenite::Utf8Bytes),
    Binary(usize, Bytes),
    Close(String),
}

/// Complete the client-side hyper upgrade response, connect upstream via cached
/// DNS + shared TLS, and spawn frame proxying for an already-identified
/// WebSocket request.
pub async fn handle_hyper_upgrade(
    req: Request<Incoming>,
    target_url: String,
    forward_headers: HeaderMap,
    upstream: WsUpstream<'_>,
    app_state: Arc<AppState>,
    mut meta: WebSocketCaptureMeta,
) -> Result<Response<BoxBody<Bytes, hyper::Error>>> {
    let client_response_template = create_response_with_body(&req, || ()).map_err(|e| {
        PostGateError::Proxy(format!("Invalid WebSocket handshake: {}", e))
    })?;

    let start_time = std::time::Instant::now();
    if meta.capture {
        emit_started(&app_state, &meta, None);
    }

    let client_requested_protocol = forward_headers.get("sec-websocket-protocol").is_some();
    let upstream_request = build_upstream_request(&target_url, &forward_headers)?;
    let handshake = with_timeout(
        upstream.timeout_ms,
        connect_upstream_ws(&upstream, upstream_request),
    );
    let handshake = match upstream.host_override.clone() {
        Some(ov) => DNS_HOST_OVERRIDE.scope(ov, handshake).await,
        None => handshake.await,
    };
    let duration_ms = start_time.elapsed().as_millis() as u64;
    let (server_ws, upstream_headers) = match handshake {
        Ok(WsHandshake::Accepted(ws, headers)) => (*ws, headers),
        Ok(WsHandshake::Rejected(response)) => {
            if meta.capture {
                emit_rejected(
                    &app_state,
                    &meta,
                    response.status().as_u16(),
                    headermap_to_flat(response.headers()),
                    response.body(),
                    duration_ms,
                );
            }
            return Ok(response.map(|body| {
                Full::new(body)
                    .map_err(|_: std::convert::Infallible| unreachable!())
                    .boxed()
            }));
        }
        Err(e) => {
            if meta.capture {
                emit_error(&app_state, &meta, &e.to_string(), duration_ms);
            }
            return Err(e);
        }
    };

    let response = client_handshake_response(
        &client_response_template,
        &upstream_headers,
        client_requested_protocol,
    )?;
    meta.response_headers = headermap_to_flat(response.headers());
    if meta.capture {
        emit_started(&app_state, &meta, Some(response.status().as_u16()));
    }

    let request_id = meta.request_id.clone();
    let app_state_clone = app_state.clone();
    let shutdown = upstream.shutdown;
    let proxy = WebSocketProxy::new(request_id.clone(), app_state).with_capture_meta(meta);
    let upgrade_error_meta = if proxy.capture {
        proxy.capture_meta.clone()
    } else {
        None
    };

    tokio::task::spawn(async move {
        match hyper::upgrade::on(req).await {
            Ok(upgraded) => {
                let io = hyper_util::rt::TokioIo::new(upgraded);
                if let Err(e) = proxy.proxy_after_handshake(io, server_ws, shutdown).await {
                    tracing::debug!("WebSocket proxy error for {}: {}", request_id, e);
                }
            }
            Err(e) => {
                tracing::error!("WebSocket upgrade error: {}", e);
                if let Some(meta) = upgrade_error_meta.as_ref() {
                    emit_error(
                        &app_state_clone,
                        meta,
                        &format!("WebSocket upgrade error: {}", e),
                        0,
                    );
                }
            }
        }
    });

    Ok(response)
}

fn build_upstream_request(
    target_url: &str,
    forward_headers: &HeaderMap,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    let mut request = target_url
        .into_client_request()
        .map_err(|e| PostGateError::Proxy(format!("WS request error: {}", e)))?;

    // Preserve all non-hop-by-hop client & rule-modified headers (including
    // custom auth headers like `X-Api-Key`, `Sec-WebSocket-Protocol`,
    // multi-value `Cookie`, and explicit `Host` overrides), while leaving
    // tungstenite's generated handshake headers intact. Extensions must not be
    // offered: frames are decoded here, and compression isn't supported.
    let mut cleared_names = std::collections::HashSet::new();
    for (name, value) in forward_headers.iter() {
        let key = name.as_str();
        if matches!(
            key,
            "connection"
                | "upgrade"
                | "keep-alive"
                | "proxy-connection"
                | "transfer-encoding"
                | "te"
                | "trailer"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "sec-websocket-key"
                | "sec-websocket-version"
                | "sec-websocket-accept"
                | "sec-websocket-extensions"
                | "content-length"
        ) || key.starts_with(':')
        {
            continue;
        }
        if key == "host" {
            request
                .headers_mut()
                .insert(HeaderName::from_static("host"), value.clone());
            continue;
        }
        if cleared_names.insert(name.clone()) {
            request.headers_mut().remove(name);
        }
        request.headers_mut().append(name.clone(), value.clone());
    }

    Ok(request)
}

fn client_handshake_response(
    template: &tokio_tungstenite::tungstenite::handshake::server::Response,
    upstream_headers: &HeaderMap,
    client_requested_protocol: bool,
) -> Result<Response<BoxBody<Bytes, hyper::Error>>> {
    let mut builder = Response::builder().status(template.status());

    for (name, value) in template.headers() {
        builder = builder.header(name, value);
    }

    // Pass on the server's own headers (`Set-Cookie`, …), but not the ones that
    // belong to its handshake.
    for (name, value) in upstream_headers {
        if matches!(
            name.as_str(),
            "connection"
                | "upgrade"
                | "keep-alive"
                | "transfer-encoding"
                | "content-length"
                | "sec-websocket-accept"
                | "sec-websocket-extensions"
        ) || (name == "sec-websocket-protocol" && !client_requested_protocol)
        {
            continue;
        }
        builder = builder.header(name, value);
    }

    builder
        .body(
            Full::new(Bytes::new())
                .map_err(|_: std::convert::Infallible| unreachable!())
                .boxed(),
        )
        .map_err(|e| PostGateError::Proxy(format!("WS response error: {}", e)))
}

/// Report the request, and again once the server has accepted it with `status`.
fn emit_started(app_state: &Arc<AppState>, meta: &WebSocketCaptureMeta, status: Option<u16>) {
    app_state.emit_request_event_owned(CapturedRequestEvent {
        id: meta.request_id.clone(),
        event_type: RequestEventType::Started,
        data: CapturedRequestData {
            id: meta.request_id.clone(),
            timestamp: meta.timestamp,
            method: meta.method.clone(),
            url: meta.url.clone(),
            host: meta.host.clone(),
            path: meta.path.clone(),
            request_headers: Some(meta.request_headers.clone()),
            response_status: status,
            response_headers: status.map(|_| meta.response_headers.clone()),
            matched_rules: meta.matched_rules.clone(),
            protocol: "websocket".to_string(),
            request_size: 0,
            tls_version: meta.tls_version.clone(),
            remote_addr: meta.remote_addr.clone(),
            ..Default::default()
        },
    });
}

/// Report a handshake that was answered with a regular response.
pub(crate) fn emit_rejected(
    app_state: &Arc<AppState>,
    meta: &WebSocketCaptureMeta,
    status: u16,
    response_headers: HashMap<String, String>,
    body: &Bytes,
    duration_ms: u64,
) {
    app_state
        .body_storage
        .store_response_body_sync(&meta.request_id, CapturedBody::new(body.clone(), false));
    app_state.emit_request_event_owned(CapturedRequestEvent {
        id: meta.request_id.clone(),
        event_type: RequestEventType::Completed,
        data: CapturedRequestData {
            id: meta.request_id.clone(),
            timestamp: meta.timestamp,
            method: meta.method.clone(),
            url: meta.url.clone(),
            host: meta.host.clone(),
            path: meta.path.clone(),
            request_headers: Some(meta.request_headers.clone()),
            response_status: Some(status),
            response_headers: Some(response_headers),
            duration_ms: Some(duration_ms),
            matched_rules: meta.matched_rules.clone(),
            protocol: "websocket".to_string(),
            response_size: Some(body.len() as u64),
            tls_version: meta.tls_version.clone(),
            remote_addr: meta.remote_addr.clone(),
            ..Default::default()
        },
    });
    app_state.persist_body(meta.request_id.clone(), body.clone(), false);
}

pub(crate) fn emit_error(app_state: &Arc<AppState>, meta: &WebSocketCaptureMeta, error: &str, duration: u64) {
    app_state.emit_request_event_owned(CapturedRequestEvent {
        id: meta.request_id.clone(),
        event_type: RequestEventType::Error,
        data: CapturedRequestData {
            id: meta.request_id.clone(),
            timestamp: meta.timestamp,
            method: meta.method.clone(),
            url: meta.url.clone(),
            host: meta.host.clone(),
            path: meta.path.clone(),
            request_headers: Some(meta.request_headers.clone()),
            duration_ms: Some(duration),
            matched_rules: meta.matched_rules.clone(),
            protocol: "websocket".to_string(),
            request_size: 0,
            error: Some(error.to_string()),
            tls_version: meta.tls_version.clone(),
            remote_addr: meta.remote_addr.clone(),
            ..Default::default()
        },
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_websocket_upgrade() {
        let mut headers = HashMap::new();
        headers.insert("upgrade".to_string(), "websocket".to_string());
        headers.insert("connection".to_string(), "Upgrade".to_string());
        headers.insert(
            "sec-websocket-key".to_string(),
            "dGhlIHNhbXBsZSBub25jZQ==".to_string(),
        );

        assert!(is_websocket_upgrade(&headers));
    }

    #[test]
    fn test_is_not_websocket_upgrade() {
        let headers = HashMap::new();
        assert!(!is_websocket_upgrade(&headers));

        let mut headers = HashMap::new();
        headers.insert("upgrade".to_string(), "h2c".to_string());
        assert!(!is_websocket_upgrade(&headers));
    }

    #[test]
    fn test_build_ws_url() {
        assert_eq!(
            build_ws_url("example.com", 80, "/ws", false),
            "ws://example.com/ws"
        );
        assert_eq!(
            build_ws_url("example.com", 443, "/ws", true),
            "wss://example.com/ws"
        );
        assert_eq!(
            build_ws_url("example.com", 8080, "/ws", false),
            "ws://example.com:8080/ws"
        );
        assert_eq!(
            build_ws_url("example.com", 8443, "/ws", true),
            "wss://example.com:8443/ws"
        );
    }
}
