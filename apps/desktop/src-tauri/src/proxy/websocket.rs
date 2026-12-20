//! WebSocket proxy support with low-latency frame forwarding & bounded capture.
//!
//! Improvements:
//! - Upstream connections use [`CachingDnsResolver::connect_tcp`] (`TCP_NODELAY`,
//!   cached DNS, Happy Eyeballs) and PostGate's shared `rustls` TLS connector
//!   (with session resumption) for `wss://`.
//! - Frames are forwarded to the peer BEFORE capture encoding/emission so frame
//!   capture never adds latency to the wire path.
//! - Binary frame capture payloads are capped to avoid multi-MB base64 stalls.

use crate::proxy::dns::CachingDnsResolver;
use crate::proxy::tls::{create_tls_connector_with_alpn, parse_server_name};
use crate::state::{
    AppState, CapturedRequestData, CapturedRequestEvent, RequestEventType, StreamDirection,
    StreamEndedEvent, StreamMessage, StreamMessageEvent, StreamMessageType,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{combinators::BoxBody, BodyExt, Empty};
use hyper::body::Incoming;
use hyper::header::{HeaderMap, HeaderName};
use hyper::{Request, Response, StatusCode};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream as ClientTlsStream;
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

const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Cap base64-captured binary frame preview at 256 KiB so huge binary frames
/// never block forwarding or exhaust capture memory.
const MAX_WS_CAPTURED_FRAME_BYTES: usize = 256 * 1024;

/// Unified upstream transport stream for plain `ws://` and TLS `wss://`.
pub enum WsUpstreamStream {
    Plain(TcpStream),
    Tls(Box<ClientTlsStream<TcpStream>>),
}

impl AsyncRead for WsUpstreamStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for WsUpstreamStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

async fn connect_upstream_ws(
    dns: &CachingDnsResolver,
    request: tokio_tungstenite::tungstenite::handshake::client::Request,
) -> crate::error::Result<(
    WebSocketStream<WsUpstreamStream>,
    tokio_tungstenite::tungstenite::handshake::client::Response,
)> {
    let uri = request.uri();
    let secure = matches!(uri.scheme_str(), Some("wss" | "https"));
    let host = uri
        .host()
        .ok_or_else(|| crate::error::PostGateError::Proxy("Missing WS upstream host".into()))?
        .to_string();
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });

    let tcp = dns
        .connect_tcp(&host, port, WS_CONNECT_TIMEOUT)
        .await
        .map_err(|e| crate::error::PostGateError::Proxy(format!("WS TCP connect error: {e}")))?;

    let stream = if secure {
        let connector = create_tls_connector_with_alpn(&[b"http/1.1"])?;
        let server_name = parse_server_name(&host)?;
        let tls = connector
            .connect(server_name, tcp)
            .await
            .map_err(|e| crate::error::PostGateError::Proxy(format!("WS TLS error: {e}")))?;
        WsUpstreamStream::Tls(Box::new(tls))
    } else {
        WsUpstreamStream::Plain(tcp)
    };

    client_async(request, stream)
        .await
        .map_err(|e| crate::error::PostGateError::Proxy(format!("WS connect error: {e}")))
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
        server_ws: WebSocketStream<WsUpstreamStream>,
    ) -> crate::error::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let client_ws = WebSocketStream::from_raw_socket(client_stream, Role::Server, None).await;
        self.proxy_streams(client_ws, server_ws).await
    }

    async fn proxy_streams<C, S>(
        self,
        client_ws: WebSocketStream<C>,
        server_ws: WebSocketStream<S>,
    ) -> crate::error::Result<()>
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
    ) -> Result<Option<String>, String>
    where
        R: StreamExt<Item = Result<Message, WsError>> + Unpin,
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
    dns: &CachingDnsResolver,
    dns_override: Option<(String, std::net::IpAddr)>,
    app_state: Arc<AppState>,
    meta: WebSocketCaptureMeta,
) -> crate::error::Result<Response<BoxBody<Bytes, hyper::Error>>> {
    let client_response_template = create_response_with_body(&req, || ()).map_err(|e| {
        crate::error::PostGateError::Proxy(format!("Invalid WebSocket handshake: {}", e))
    })?;

    if meta.capture {
        emit_started(&app_state, &meta);
    }

    let client_requested_protocol = forward_headers.get("sec-websocket-protocol").is_some();
    let upstream_request = build_upstream_request(&target_url, &forward_headers)?;
    let connect_res = if let Some(ov) = dns_override {
        crate::proxy::dns::DNS_HOST_OVERRIDE
            .scope(ov, connect_upstream_ws(dns, upstream_request))
            .await
    } else {
        connect_upstream_ws(dns, upstream_request).await
    };
    let (server_ws, upstream_response) = match connect_res {
        Ok(result) => result,
        Err(e) => {
            if meta.capture {
                emit_error(&app_state, &meta, &e.to_string(), 0);
            }
            return Err(e);
        }
    };

    let response = client_handshake_response(
        &client_response_template,
        upstream_response.headers(),
        client_requested_protocol,
    )?;

    let request_id = meta.request_id.clone();
    let app_state_clone = app_state.clone();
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
                if let Err(e) = proxy.proxy_after_handshake(io, server_ws).await {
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
) -> crate::error::Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    let mut request = target_url
        .into_client_request()
        .map_err(|e| crate::error::PostGateError::Proxy(format!("WS request error: {}", e)))?;

    // Preserve all non-hop-by-hop client & rule-modified headers (including
    // custom auth headers like `X-Api-Key`, `Sec-WebSocket-Extensions`,
    // `Sec-WebSocket-Protocol`, multi-value `Cookie`, and explicit `Host`
    // overrides), while leaving tungstenite's generated handshake headers intact.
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
) -> crate::error::Result<Response<BoxBody<Bytes, hyper::Error>>> {
    let mut builder = Response::builder().status(template.status());

    for (name, value) in template.headers() {
        builder = builder.header(name, value);
    }

    if client_requested_protocol {
        if let Some(protocol) = upstream_headers.get("sec-websocket-protocol") {
            builder = builder.header("Sec-WebSocket-Protocol", protocol);
        }
    }

    builder
        .body(
            Empty::<Bytes>::new()
                .map_err(|_: std::convert::Infallible| unreachable!())
                .boxed(),
        )
        .map_err(|e| crate::error::PostGateError::Proxy(format!("WS response error: {}", e)))
}

fn emit_started(app_state: &Arc<AppState>, meta: &WebSocketCaptureMeta) {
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
            matched_rules: meta.matched_rules.clone(),
            protocol: "websocket".to_string(),
            request_size: 0,
            tls_version: meta.tls_version.clone(),
            remote_addr: meta.remote_addr.clone(),
            ..Default::default()
        },
    });
}

fn emit_error(app_state: &Arc<AppState>, meta: &WebSocketCaptureMeta, error: &str, duration: u64) {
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
