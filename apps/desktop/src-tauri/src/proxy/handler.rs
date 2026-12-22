use crate::cert::CertificateAuthority;
use crate::error::{PostGateError, Result};
use crate::plugin::{PluginRequest, PluginRequestContext};
use crate::proxy::body::{collect_body, CapturedBody, RequestCapturingBody, MAX_BODY_SIZE};
use crate::proxy::error_page::ProxyErrorKind;
use crate::proxy::headers::{
    apply_headers_to_response_builder, apply_owned_headers_to_response_builder,
    build_forward_request_headers, build_forward_response_headers, headermap_to_flat,
    strip_hop_by_hop_request_headers, sync_request_body_headers,
};
use crate::proxy::sse;
use crate::proxy::throttle::{ThrottleConfig, ThrottledBody};
use crate::proxy::websocket;
use crate::proxy::BodyStorage;
use crate::rules::{
    apply_request_rules_with_values, apply_response_rules_with_values, feature, is_enabled,
    persist_request_writes, remote_resource_urls_for_request,
    remote_resource_urls_for_response_context, rules_have_response_actions,
    is_url_mapping, rules_may_short_circuit_request, rules_may_use_values,
    rules_require_request_body,
    rules_require_response_body_for_response, MatchedRule, RequestModification,
    RequestWriteContext, ResolveCtx, ResolvedResources, RuleEngine,
};
use crate::state::{AppState, CapturedRequestData, CapturedRequestEvent, RequestEventType};
use crate::values::RequestCtx;
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::header::HeaderMap;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::chain::{open_tunnel, BoxedStream, PrefixedStream, Stream};
use super::dns::{CachingDnsResolver, HostOverride, DNS_HOST_OVERRIDE};
use super::forward::{apply_request_url_modifications, ForwardTarget};
use super::passthrough::{PassthroughCapturingBody, PassthroughMeta, PassthroughTimingBase};
use super::resource::RemoteResourceCache;
use super::tls::TlsAcceptor;
use super::tunnel::tunnel_connection;
use super::upstream::{SharedClient, UpstreamTimingSample, UPSTREAM_TIMING};

/// The active CA, replaced when the user regenerates or imports one.
pub type SharedCa = Arc<parking_lot::RwLock<Arc<CertificateAuthority>>>;

/// Context passed through the proxy pipeline
pub struct ProxyContext {
    pub ca: SharedCa,
    pub listen_port: AtomicU16,
    pub rule_engine: Arc<RuleEngine>,
    pub body_storage: Arc<BodyStorage>,
    pub app_state: Arc<AppState>,
    pub enable_http2: bool,
    /// Shared hyper client used for ALL upstream forwarding.
    pub upstream_client: SharedClient,
    /// Shared single-flight TTL DNS resolver for upstream connections,
    /// speculative CONNECT prewarming, passthrough tunneling, and WebSockets.
    pub dns_resolver: CachingDnsResolver,
    /// Shared cache for remote `http(s)` resources referenced by whistle rules.
    pub remote_resource_cache: RemoteResourceCache,
    /// Cancelled when the proxy is stopped, which ends all connections.
    pub shutdown: CancellationToken,
}

/// Where to send a request.
pub(crate) struct ResolvedUpstreamTarget {
    pub url: String,
    /// Connect somewhere else than `url` says.
    pub host_override: Option<HostOverride>,
    /// `Host` header to send instead of the one derived from `url`.
    pub host_header: Option<String>,
}

pub(crate) fn resolve_upstream_target(
    original_url: &str,
    original_host: &str,
    original_port: u16,
    original_scheme: &str,
    modification: &RequestModification,
) -> std::result::Result<ResolvedUpstreamTarget, PostGateError> {
    let url_modified = modification.target_host.is_some()
        || modification.path.is_some()
        || modification.query_params.is_some();
    if !url_modified {
        return Ok(ResolvedUpstreamTarget {
            url: original_url.to_string(),
            host_override: None,
            host_header: modification.host_header.clone(),
        });
    }

    let mut host_override = None;
    let mut host_header = None;

    let base_url = if let Some(raw_target) = &modification.target_host {
        let raw_target = raw_target.trim();
        let remaining_path = modification.remaining_path.as_deref().unwrap_or("");
        let mut target = ForwardTarget::parse(raw_target, remaining_path, original_scheme)?;

        // `host://1.2.3.4` only picks another server; to the server it must look
        // like the original request. A full URL replaces the origin altogether.
        if !is_url_mapping(raw_target) {
            if !has_explicit_port(raw_target) {
                target.port = original_port;
            }
            if matches!(target.scheme.as_str(), "https" | "wss") {
                // TLS SNI, certificate validation and `:authority` follow the
                // URL, so keep the domain there and only redirect the socket.
                if strip_brackets(original_host).parse::<IpAddr>().is_err() {
                    host_override = Some(HostOverride {
                        host: original_host.to_string(),
                        target: std::mem::replace(&mut target.host, original_host.to_string()),
                    });
                }
            } else {
                let default_port = if matches!(original_scheme, "https" | "wss") {
                    443
                } else {
                    80
                };
                host_header = Some(if original_port == default_port {
                    original_host.to_string()
                } else {
                    format!("{}:{}", bracket_ipv6(original_host), original_port)
                });
            }
        }
        target.build_url()
    } else {
        original_url.to_string()
    };

    let url = apply_request_url_modifications(
        &base_url,
        modification.path.as_deref(),
        modification.query_params.as_deref(),
    )?;

    Ok(ResolvedUpstreamTarget {
        url,
        host_override,
        host_header: modification.host_header.clone().or(host_header),
    })
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}

fn bracket_ipv6(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{}]", host)
    } else {
        host.to_string()
    }
}

/// Whether a `host[:port]` target names a port.
fn has_explicit_port(target: &str) -> bool {
    match target.rsplit_once(']') {
        Some((_, rest)) => rest.starts_with(':'),
        None => target.matches(':').count() == 1,
    }
}

/// Makes hyper close the client connection without sending a response, as
/// `enable://abort` asks for.
#[derive(Debug)]
pub(crate) struct ConnectionAborted;

impl std::fmt::Display for ConnectionAborted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(ABORTED_BY_RULE)
    }
}

impl std::error::Error for ConnectionAborted {}

pub(crate) const ABORTED_BY_RULE: &str = "Connection aborted by rule";

pub(crate) type ServiceResult =
    std::result::Result<Response<BoxBody<Bytes, hyper::Error>>, ConnectionAborted>;

/// Makes sure that a request doesn't stay pending in the capture list when its
/// handler ends early, which happens when the client goes away.
pub(crate) struct PendingRequest {
    app_state: Option<Arc<AppState>>,
    request_id: String,
    start_time: std::time::Instant,
}

impl PendingRequest {
    pub(crate) fn new(
        ctx: &ProxyContext,
        capture: bool,
        request_id: &str,
        start_time: std::time::Instant,
    ) -> Self {
        Self {
            app_state: capture.then(|| Arc::clone(&ctx.app_state)),
            request_id: request_id.to_string(),
            start_time,
        }
    }

    /// From here on the streaming response body reports the outcome.
    pub(crate) fn hand_over(&mut self) {
        self.app_state = None;
    }
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        if let Some(app_state) = self.app_state.take() {
            app_state.emit_request_cancelled(
                std::mem::take(&mut self.request_id),
                self.start_time.elapsed().as_millis() as u64,
            );
        }
    }
}

/// Status of the error page shown when the upstream server can't be reached.
pub(crate) fn upstream_error_status(error: &PostGateError) -> u16 {
    match error {
        PostGateError::UpstreamTimeout(_) => 504,
        _ => 502,
    }
}

/// A complete response body, sent slowly if `resSpeed://` says so.
pub(crate) fn response_body_at_speed(
    body: Bytes,
    speed_kbps: Option<u64>,
) -> BoxBody<Bytes, hyper::Error> {
    match speed_kbps {
        Some(kbps) => ThrottledBody::new(body, ThrottleConfig::from_kbps(kbps))
            .map_err(|_: std::convert::Infallible| unreachable!())
            .boxed(),
        None => Full::new(body).map_err(|_| unreachable!()).boxed(),
    }
}

pub(crate) fn emit_error(ctx: &ProxyContext, capture: bool, data: CapturedRequestData) {
    if capture {
        ctx.app_state.emit_request_event_owned(CapturedRequestEvent {
            id: data.id.clone(),
            event_type: RequestEventType::Error,
            data,
        });
    }
}

/// Build an infallible `Response<BoxBody<Bytes, hyper::Error>>`, degrading to a
/// static `502 Bad Gateway` response if `hyper::http::response::Builder` entered
/// an error state (e.g. invalid header bytes) rather than aborting the process.
pub(crate) fn build_box_response(
    builder: hyper::http::response::Builder,
    body: BoxBody<Bytes, hyper::Error>,
) -> Response<BoxBody<Bytes, hyper::Error>> {
    match builder.body(body) {
        Ok(resp) => resp,
        Err(err) => {
            tracing::error!("HTTP response builder failed (returning 502): {}", err);
            let msg = Bytes::from(format!("Bad Gateway: invalid HTTP response ({err})"));
            let mut resp = Response::new(Full::new(msg).map_err(|_| unreachable!()).boxed());
            *resp.status_mut() = StatusCode::BAD_GATEWAY;
            resp
        }
    }
}

/// Handle an incoming connection
pub async fn handle_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    ctx: Arc<ProxyContext>,
) -> Result<()> {
    let io = TokioIo::new(stream);
    let client_ip: Arc<str> = Arc::from(peer_addr.ip().to_string());
    let peer_addr_str: Arc<str> = Arc::from(peer_addr.to_string());
    let ctx_clone = ctx.clone();

    http1::Builder::new()
        .preserve_header_case(true)
        .title_case_headers(true)
        .serve_connection(
            io,
            service_fn(move |req| {
                let ctx = ctx_clone.clone();
                let addr = peer_addr;
                let client_ip = Arc::clone(&client_ip);
                let peer_addr_str = Arc::clone(&peer_addr_str);
                async move { handle_request(req, addr, client_ip, peer_addr_str, ctx).await }
            }),
        )
        .with_upgrades()
        .await
        .map_err(|e| crate::error::PostGateError::Proxy(format!("HTTP error: {}", e)))?;

    Ok(())
}

/// Handle a single HTTP request
async fn handle_request(
    req: Request<Incoming>,
    peer_addr: SocketAddr,
    client_ip: Arc<str>,
    peer_addr_str: Arc<str>,
    ctx: Arc<ProxyContext>,
) -> ServiceResult {
    let request_id = Uuid::new_v4().to_string();
    let start_time = std::time::Instant::now();
    let timestamp = chrono::Utc::now().timestamp_millis();

    // Check if this is a CONNECT request (HTTPS tunnel)
    if req.method() == Method::CONNECT {
        return handle_connect(req, &request_id, timestamp, peer_addr, ctx).await;
    }

    // Extract request info (reconstructing full absolute URL when a direct
    // HTTP client sends an origin-form request like `GET /path HTTP/1.1`).
    let method = req.method().to_string();
    let is_origin_form = req.uri().scheme().is_none();
    let host = extract_host(&req);
    let path = req
        .uri()
        .path_and_query()
        .map(|pq| pq.to_string())
        .unwrap_or_else(|| "/".to_string());
    if is_origin_form && (host.is_empty() || host == "unknown") {
        return Ok(error_response(
            400,
            ProxyErrorKind::Request,
            "Missing Host header in origin-form HTTP request",
        ));
    }

    // Flat map for rule matching & capture metadata; avoid cloning the full
    // `HeaderMap` on the common zero-rule path (where `parts.headers` is moved
    // directly upstream with zero per-header clones).
    let request_headers: HashMap<String, String> = headermap_to_flat(req.headers());
    let content_type = request_headers.get("content-type").cloned();
    let protocol = req.uri().scheme_str().unwrap_or("http").to_string();
    let port = extract_port(&req, if protocol == "https" { 443 } else { 80 });
    let uri = if is_origin_form {
        let formatted_host = if host.contains(':') && !host.starts_with('[') {
            format!("[{}]", host)
        } else {
            host.clone()
        };
        if port == 80 {
            format!("http://{}{}", formatted_host, path)
        } else {
            format!("http://{}:{}{}", formatted_host, port, path)
        }
    } else {
        req.uri().to_string()
    };

    if let Some(page) = ctx.own_page(&method, &uri).await {
        return Ok(page);
    }

    // Check if this is a WebSocket upgrade request
    if websocket::is_websocket_upgrade(&request_headers) {
        return handle_websocket_upgrade(
            req,
            WebSocketRequest {
                request_id,
                timestamp,
                host: &host,
                path: &path,
                port,
                secure: matches!(protocol.as_str(), "https" | "wss"),
                headers: &request_headers,
                client_ip: &client_ip,
                remote_addr: peer_addr_str.to_string(),
                tls_version: None,
            },
            &ctx,
        )
        .await;
    }

    // Match rules for this request
    let rule_match_start = std::time::Instant::now();
    let matched_rules = ctx.rule_engine.match_request_with_client_ip(
        &method,
        &host,
        &path,
        &protocol,
        port,
        &request_headers,
        Some(&client_ip),
    );
    let rule_match_us = rule_match_start.elapsed().as_micros() as u64;
    let has_matched_rules = !matched_rules.is_empty();
    let matched_rule_ids: Vec<String> = if has_matched_rules {
        matched_rules
            .iter()
            .map(|r| r.rule.raw_line.clone())
            .collect()
    } else {
        Vec::new()
    };

    let (parts, body) = req.into_parts();

    // Buffer only when a matched action actually needs request bytes.
    let buffer_request_body = has_matched_rules
        && (rules_require_request_body(&matched_rules)
            || rules_may_short_circuit_request(&matched_rules));
    let (request_body, streaming_body) = if buffer_request_body {
        let request_body = match collect_body(body, MAX_BODY_SIZE).await {
            Ok(body) => body,
            Err(error) => {
                emit_error_event(
                    &ctx,
                    true,
                    &request_id,
                    timestamp,
                    &method,
                    &uri,
                    &host,
                    &path,
                    &request_headers,
                    &matched_rule_ids,
                    Some(&peer_addr_str),
                    start_time.elapsed().as_millis() as u64,
                    &error.to_string(),
                );
                return Ok(error_response(
                    502,
                    ProxyErrorKind::Request,
                    &format!("Failed to read request body: {error}"),
                ));
            }
        };
        (Some(request_body), None)
    } else {
        (None, Some(body))
    };

    let request_size = Arc::new(AtomicU64::new(
        request_body
            .as_ref()
            .map(|body| body.size as u64)
            .unwrap_or(0),
    ));

    // Zero-rule fast path + lazy values/query/cookie fast path for simple
    // matched rules (e.g. `host://127.0.0.1:3000` without `{values}`).
    let (query_map, cookie_map, now_ms, mut remote_resources, mut request_modification) =
        if has_matched_rules {
            let uses_values = rules_may_use_values(&matched_rules);
            let (query_map, cookie_map, now_ms) = if uses_values {
                let _ = ctx.app_state.ensure_values_loaded().await;
                (
                    build_query_map(&uri),
                    build_cookie_map(&request_headers),
                    chrono::Utc::now().timestamp_millis(),
                )
            } else {
                (HashMap::new(), HashMap::new(), timestamp)
            };
            let values_ctx = RequestCtx {
                url: &uri,
                method: &method,
                client_ip: &client_ip,
                req_headers: &request_headers,
                query: &query_map,
                req_cookies: &cookie_map,
                now_ms,
                response: None,
            };
            let remote_urls = remote_resource_urls_for_request(&matched_rules);
            let remote_resources: ResolvedResources = if remote_urls.is_empty() {
                ResolvedResources::new()
            } else {
                ctx.remote_resource_cache
                    .fetch_all(&ctx.upstream_client, &remote_urls)
                    .await
            };
            let resolve_ctx = ResolveCtx {
                store: uses_values.then_some(&ctx.app_state.values_store),
                ctx: uses_values.then_some(&values_ctx),
                remote_resources: Some(&remote_resources),
            };
            let request_modification = apply_request_rules_with_values(
                &matched_rules,
                &uri,
                &method,
                &request_headers,
                request_body.as_ref().map(|body| &body.data),
                &resolve_ctx,
            );
            (
                query_map,
                cookie_map,
                now_ms,
                remote_resources,
                request_modification,
            )
        } else {
            (
                HashMap::new(),
                HashMap::new(),
                timestamp,
                ResolvedResources::new(),
                crate::rules::RequestModification::default(),
            )
        };
    let values_ctx = RequestCtx {
        url: &uri,
        method: &method,
        client_ip: &client_ip,
        req_headers: &request_headers,
        query: &query_map,
        req_cookies: &cookie_map,
        now_ms,
        response: None,
    };

    let capture = !has_matched_rules || crate::rules::capture_enabled(&request_modification);

    // `enable://abort` — close the connection without a response.
    if has_matched_rules && crate::rules::should_abort(&request_modification) {
        tracing::debug!("abort matched for {}; closing connection", uri);
        emit_error_event(
            &ctx,
            capture,
            &request_id,
            timestamp,
            &method,
            &uri,
            &host,
            &path,
            &request_headers,
            &matched_rule_ids,
            Some(&peer_addr_str),
            start_time.elapsed().as_millis() as u64,
            ABORTED_BY_RULE,
        );
        return Err(ConnectionAborted);
    }

    let force_res_write =
        has_matched_rules && is_enabled(&request_modification, feature::FORCE_RES_WRITE);

    let final_method = request_modification
        .method
        .as_deref()
        .and_then(|m| Method::from_bytes(m.as_bytes()).ok())
        .unwrap_or_else(|| parts.method.clone());
    let final_method_str = if request_modification.method.is_some() {
        final_method.to_string()
    } else {
        method.clone()
    };

    let mut body_to_send = request_modification
        .body
        .clone()
        .or_else(|| request_body.as_ref().map(|body| body.data.clone()))
        .unwrap_or_default();
    if let Some(speed_kbps) = request_modification.speed_kbps {
        body_to_send = super::throttle::apply_throttle(body_to_send, Some(speed_kbps)).await;
    }
    if let Some(request_body) = &request_body {
        sync_request_body_headers(
            &mut request_modification.headers,
            &request_body.data,
            &body_to_send,
        );
    }

    // Build the target URI using ForwardTarget for whistle-compatible path forwarding.
    let url_modified = request_modification.target_host.is_some()
        || request_modification.path.is_some()
        || request_modification.query_params.is_some();
    let resolved_target =
        resolve_upstream_target(&uri, &host, port, &protocol, &request_modification);
    let (target_uri, host_override, host_header) = match &resolved_target {
        Ok(rt) => (
            rt.url.clone(),
            rt.host_override.clone(),
            rt.host_header.clone(),
        ),
        Err(e) => {
            tracing::error!("Failed to apply URL modifications for {}: {}", uri, e);
            (uri.clone(), None, None)
        }
    };
    let display_uri = target_uri.clone();
    let display_path = if url_modified {
        path_and_query_from_url(&display_uri).unwrap_or_else(|| path.clone())
    } else {
        path.clone()
    };

    // Build the outgoing request headers: when no rules matched (or matched
    // rules did not alter request headers), strip hop-by-hop headers in place
    // without cloning `parts.headers`!
    let forward_header_map: HeaderMap = if has_matched_rules {
        build_forward_request_headers(
            &parts.headers,
            &request_headers,
            &request_modification.headers,
            &request_modification.headers_to_remove,
            host_header.as_deref(),
        )
    } else {
        let mut hm = parts.headers;
        strip_hop_by_hop_request_headers(&mut hm);
        hm
    };
    if !request_modification.write_files.is_empty() {
        let forward_headers = headermap_to_flat(&forward_header_map);
        persist_request_writes(
            &request_modification.write_files,
            RequestWriteContext {
                method: &final_method_str,
                url: &target_uri,
                headers: &forward_headers,
                body: &body_to_send,
                force: is_enabled(&request_modification, feature::FORCE_REQ_WRITE),
            },
        );
    }

    // Emit request started event (after rule match so `disable://capture`
    // can suppress it). Users typically care about the Completed event in
    // the UI, but we still want to surface Started for long-running requests.
    if capture {
        ctx.app_state.emit_request_event_owned(CapturedRequestEvent {
            id: request_id.clone(),
            event_type: RequestEventType::Started,
            data: CapturedRequestData {
                id: request_id.clone(),
                timestamp,
                method: final_method_str.clone(),
                url: display_uri.clone(),
                host: host.clone(),
                path: display_path.clone(),
                request_headers: Some(request_headers.clone()),
                protocol: "http1".to_string(),
                content_type: content_type.clone(),
                remote_addr: Some(peer_addr_str.to_string()),
                matched_rules: matched_rule_ids.clone(),
                ..Default::default()
            },
        });
    }

    if let (true, Some(request_body)) = (capture, request_body.as_ref()) {
        if request_body.size > 0 {
            ctx.body_storage
                .store_request_body_sync(&request_id, request_body.clone());
            ctx.app_state
                .persist_body(request_id.clone(), request_body.capture_bytes(), true);
        }
    }
    let mut pending = PendingRequest::new(&ctx, capture, &request_id, start_time);

    // `reqDelay://` also delays responses made up by rules and plugins.
    if let Some(delay_ms) = request_modification.delay_ms {
        tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
    }

    // Handle short-circuit responses (e.g., redirect, file, statusCode)
    if let Some(short_circuit) = request_modification.short_circuit {
        let response_headers = short_circuit.headers;
        let response_content_type = response_headers.get("content-type").cloned();
        prefetch_response_remote_resources(
            &ctx,
            &mut remote_resources,
            &matched_rules,
            &uri,
            &method,
            &request_headers,
            &response_headers,
            short_circuit.status,
            response_content_type.as_deref(),
        )
        .await;
        let resolve_ctx = ResolveCtx {
            store: Some(&ctx.app_state.values_store),
            ctx: Some(&values_ctx),
            remote_resources: Some(&remote_resources),
        };
        let final_response = super::direct_response::finalize_direct_response(
            super::direct_response::DirectResponseContext {
                matched_rules: &matched_rules,
                original_url: &uri,
                original_method: &method,
                method: &final_method_str,
                request_headers: &request_headers,
                status: short_circuit.status,
                response_headers,
                body: short_circuit.body,
                resolve_ctx: &resolve_ctx,
                force_res_write,
                debug_port: ctx.app_state.debug_port_for_injection().await,
            },
        )
        .await;
        let duration = start_time.elapsed().as_millis() as u64;

        let response_body = CapturedBody {
            data: final_response.body.clone(),
            size: final_response.body.len(),
            truncated: false,
        };
        if capture {
            ctx.body_storage
                .store_response_body(&request_id, response_body.clone())
                .await;
            ctx.app_state
                .persist_body(request_id.clone(), response_body.capture_bytes(), false);
        }

        // Emit completion event
        if capture {
            ctx.app_state.emit_request_event(&CapturedRequestEvent {
                id: request_id.clone(),
                event_type: RequestEventType::Completed,
                data: CapturedRequestData {
                    id: request_id,
                    timestamp,
                    method: final_method_str,
                    url: display_uri,
                    host,
                    path: display_path,
                    request_headers: Some(request_headers),
                    response_status: Some(final_response.status),
                    response_headers: Some(final_response.flat_headers.clone()),
                    duration_ms: Some(duration),
                    matched_rules: matched_rule_ids,
                    protocol: "http1".to_string(),
                    content_type: final_response.flat_headers.get("content-type").cloned(),
                    request_size: request_size.load(Ordering::Relaxed),
                    response_size: Some(final_response.body.len() as u64),
                    ..Default::default()
                },
            });
        }

        let builder = Response::builder().status(final_response.status);
        let builder = apply_headers_to_response_builder(builder, &final_response.headers);
        return Ok(build_box_response(
            builder,
            response_body_at_speed(final_response.body, final_response.speed_kbps),
        ));
    }

    // Apply plugin handleRequest if a plugin was matched
    if let Some(ref plugin_info) = request_modification.plugin {
        let plugin_request = PluginRequest {
            id: request_id.clone(),
            method: final_method_str.clone(),
            url: display_uri.clone(),
            host: host.clone(),
            path: display_path.clone(),
            query: extract_query_params(&display_uri),
            headers: request_headers.clone(),
            body: Some(base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                &body_to_send,
            )),
            body_base64: true,
            timestamp,
        };

        let plugin_context = PluginRequestContext {
            rule_config: match &plugin_info.config {
                serde_json::Value::Object(map) => {
                    map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                }
                _ => std::collections::HashMap::new(),
            },
            matched_pattern: display_uri.clone(),
        };

        let plugin_handle = ctx.app_state.plugin_call_handle(&plugin_info.name).await;
        match match plugin_handle {
            Ok(handle) => handle.handle_request(plugin_request, plugin_context).await,
            Err(e) => Err(e),
        } {
            Ok(Some(modified)) => {
                let decoded_body = if modified.body_base64 {
                    modified
                        .body
                        .as_ref()
                        .and_then(|b| {
                            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b)
                                .ok()
                        })
                        .map(Bytes::from)
                } else {
                    modified.body.as_ref().map(|b| Bytes::from(b.clone()))
                };
                let body_bytes = decoded_body.unwrap_or_default();
                let response_headers = modified.headers;
                let response_content_type = response_headers.get("content-type").cloned();
                prefetch_response_remote_resources(
                    &ctx,
                    &mut remote_resources,
                    &matched_rules,
                    &uri,
                    &method,
                    &request_headers,
                    &response_headers,
                    modified.status,
                    response_content_type.as_deref(),
                )
                .await;
                let resolve_ctx = ResolveCtx {
                    store: Some(&ctx.app_state.values_store),
                    ctx: Some(&values_ctx),
                    remote_resources: Some(&remote_resources),
                };
                let final_response = super::direct_response::finalize_direct_response(
                    super::direct_response::DirectResponseContext {
                        matched_rules: &matched_rules,
                        original_url: &uri,
                        original_method: &method,
                        method: &final_method_str,
                        request_headers: &request_headers,
                        status: modified.status,
                        response_headers,
                        body: body_bytes,
                        resolve_ctx: &resolve_ctx,
                        force_res_write,
                        debug_port: ctx.app_state.debug_port_for_injection().await,
                    },
                )
                .await;
                let duration = start_time.elapsed().as_millis() as u64;

                let response_body = CapturedBody {
                    data: final_response.body.clone(),
                    size: final_response.body.len(),
                    truncated: false,
                };
                if capture {
                    ctx.body_storage
                        .store_response_body(&request_id, response_body.clone())
                        .await;
                    ctx.app_state.persist_body(
                        request_id.clone(),
                        response_body.capture_bytes(),
                        false,
                    );
                }

                if capture {
                    ctx.app_state.emit_request_event(&CapturedRequestEvent {
                        id: request_id.clone(),
                        event_type: RequestEventType::Completed,
                        data: CapturedRequestData {
                            id: request_id,
                            timestamp,
                            method: final_method_str,
                            url: display_uri,
                            host,
                            path: display_path,
                            request_headers: Some(request_headers),
                            response_status: Some(final_response.status),
                            response_headers: Some(final_response.flat_headers.clone()),
                            duration_ms: Some(duration),
                            matched_rules: matched_rule_ids,
                            protocol: "http1".to_string(),
                            content_type: final_response.flat_headers.get("content-type").cloned(),
                            request_size: request_size.load(Ordering::Relaxed),
                            response_size: Some(final_response.body.len() as u64),
                            ..Default::default()
                        },
                    });
                }

                let builder = Response::builder().status(final_response.status);
                let builder = apply_headers_to_response_builder(builder, &final_response.headers);
                return Ok(build_box_response(
                    builder,
                    response_body_at_speed(final_response.body, final_response.speed_kbps),
                ));
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(
                    "Plugin handleRequest failed for {}: {}",
                    plugin_info.name,
                    e
                );
            }
        }
    }

    if let Err(target_err) = resolved_target {
        emit_error_event(
            &ctx,
            capture,
            &request_id,
            timestamp,
            &final_method_str,
            &display_uri,
            &host,
            &display_path,
            &request_headers,
            &matched_rule_ids,
            Some(&peer_addr_str),
            start_time.elapsed().as_millis() as u64,
            &target_err.to_string(),
        );
        return Ok(error_response(
            502,
            ProxyErrorKind::Request,
            &target_err.to_string(),
        ));
    }

    if let Some(refusal) = ctx.refuse_target(&target_uri, &client_ip).await {
        emit_error_event(
            &ctx,
            capture,
            &request_id,
            timestamp,
            &final_method_str,
            &display_uri,
            &host,
            &display_path,
            &request_headers,
            &matched_rule_ids,
            Some(&peer_addr_str),
            start_time.elapsed().as_millis() as u64,
            &refusal.message,
        );
        return Ok(error_response(
            refusal.status,
            ProxyErrorKind::Request,
            &refusal.message,
        ));
    }

    // Avoid boxing `RequestCapturingBody` on body-less requests (GET/HEAD/etc.).
    let outgoing_body: super::upstream::UpstreamBody = match streaming_body {
        Some(body) if body.is_end_stream() => Empty::<Bytes>::new()
            .map_err(|_: std::convert::Infallible| unreachable!())
            .boxed(),
        Some(body) => RequestCapturingBody::new(
            body,
            request_id.clone(),
            ctx.app_state.clone(),
            ctx.body_storage.clone(),
            request_size.clone(),
            capture,
        )
        .map_err(|e| -> super::upstream::UpstreamBoxError { Box::new(e) })
        .boxed(),
        None => Full::new(body_to_send.clone())
            .map_err(|_| unreachable!())
            .boxed(),
    };

    // Always issue a streaming upstream request first, then inspect actual
    // response `(status, headers, Content-Type)` before deciding whether to
    // buffer the body! This ensures domain rules like `debug://` or
    // `htmlAppend://` never stall TTFB on images/fonts/JS/binary/SSE streams.
    let forward_start = std::time::Instant::now();
    let upstream_timing = UpstreamTimingSample::new();
    let dispatch_fut = async {
        super::upstream::forward_stream(
            &ctx.upstream_client,
            final_method.clone(),
            &target_uri,
            forward_header_map,
            outgoing_body,
            request_modification.upstream_proxy.as_ref(),
            request_modification.timeout_ms,
        )
        .await
    };
    let stream_response = if let Some(ov) = host_override {
        UPSTREAM_TIMING
            .scope(
                Arc::clone(&upstream_timing),
                DNS_HOST_OVERRIDE.scope(ov, dispatch_fut),
            )
            .await
    } else {
        UPSTREAM_TIMING
            .scope(Arc::clone(&upstream_timing), dispatch_fut)
            .await
    };

    let wait_us = forward_start.elapsed().as_micros() as u64;
    let headers_received_at = std::time::Instant::now();
    let connect_tls_us = upstream_timing.connect_tls_us.load(Ordering::Relaxed);
    let connection_reused = upstream_timing.reused_connection.load(Ordering::Relaxed);
    let timing_base = PassthroughTimingBase {
        rule_match_us,
        connect_tls_us,
        wait_us,
        headers_received_at,
        connection_reused,
    };

    tracing::trace!(
        target: "postgate::perf",
        "[{}] upstream first byte after {}us (connect={}us, reused={})",
        request_id,
        wait_us,
        connect_tls_us,
        connection_reused
    );

    let (parts, body) = match stream_response {
        Ok(pair) => pair,
        Err(e) => {
            let error_duration = start_time.elapsed().as_millis() as u64;
            emit_error_event(
                &ctx,
                capture,
                &request_id,
                timestamp,
                &final_method_str,
                &display_uri,
                &host,
                &display_path,
                &request_headers,
                &matched_rule_ids,
                Some(&peer_addr_str),
                error_duration,
                &e.to_string(),
            );
            return Ok(error_response(
                upstream_error_status(&e),
                ProxyErrorKind::Upstream,
                &e.to_string(),
            ));
        }
    };

    let status = parts.status.as_u16();
    let raw_response_ct = parts
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let has_response_rules = has_matched_rules && rules_have_response_actions(&matched_rules);

    // 1. SSE responses ALWAYS stream live events (even under domain rules!),
    //    while still applying non-body response rules (`resHeaders://`, `resCors://`, `resDelay://`).
    if sse::is_sse_response(raw_response_ct.as_deref()) {
        let original_resp_headers = parts.headers;
        let (final_status, final_header_map) = if has_response_rules {
            let upstream_flat = headermap_to_flat(&original_resp_headers);
            let resolve_ctx = ResolveCtx {
                store: Some(&ctx.app_state.values_store),
                ctx: Some(&values_ctx),
                remote_resources: Some(&remote_resources),
            };
            let response_modification = apply_response_rules_with_values(
                &matched_rules,
                &uri,
                &method,
                &request_headers,
                &upstream_flat,
                status,
                None,
                raw_response_ct.as_deref(),
                &resolve_ctx,
            );
            if let Some(delay_ms) = response_modification.delay_ms {
                tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
            }
            let hm = build_forward_response_headers(
                &original_resp_headers,
                &upstream_flat,
                &response_modification,
                None,
            );
            (response_modification.status_code.unwrap_or(status), hm)
        } else {
            (status, original_resp_headers)
        };
        let response_headers = if capture {
            headermap_to_flat(&final_header_map)
        } else {
            HashMap::new()
        };

        if capture {
            ctx.app_state.emit_request_event_owned(CapturedRequestEvent {
                id: request_id.clone(),
                event_type: RequestEventType::Started,
                data: CapturedRequestData {
                    id: request_id.clone(),
                    timestamp,
                    method: final_method_str.clone(),
                    url: display_uri.clone(),
                    host: host.clone(),
                    path: display_path.clone(),
                    request_headers: Some(request_headers.clone()),
                    response_status: Some(final_status),
                    response_headers: Some(response_headers.clone()),
                    matched_rules: matched_rule_ids.clone(),
                    protocol: "sse".to_string(),
                    content_type: raw_response_ct.clone(),
                    request_size: request_size.load(Ordering::Relaxed),
                    remote_addr: Some(peer_addr_str.to_string()),
                    ..Default::default()
                },
            });
        }

        pending.hand_over();
        let wrapped_body = SseCapturingBody::new_with_meta(
            body,
            request_id,
            ctx.app_state.clone(),
            capture,
            Some(SseCompleteMeta {
                timestamp,
                method: final_method_str,
                url: display_uri,
                host,
                path: display_path,
                request_headers,
                response_status: final_status,
                response_headers,
                matched_rules: matched_rule_ids,
                content_type: raw_response_ct,
                request_size,
                tls_version: None,
                remote_addr: Some(peer_addr_str.to_string()),
                request_start: start_time,
            }),
        );
        let builder = Response::builder().status(final_status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        return Ok(build_box_response(builder, wrapped_body.boxed()));
    }

    // 2. Fast streaming path when no matched rule has response-stage actions
    //    (covers both zero-rule traffic AND request-only rules like `host://`!).
    if !has_response_rules {
        let final_header_map = parts.headers;
        let final_headers = if capture {
            headermap_to_flat(&final_header_map)
        } else {
            HashMap::new()
        };
        pending.hand_over();
        let wrapped = PassthroughCapturingBody::new(
            body,
            PassthroughMeta {
                request_id,
                timestamp,
                method: final_method_str,
                url: display_uri,
                host,
                path: display_path,
                request_headers,
                response_status: status,
                response_headers: final_headers,
                matched_rules: matched_rule_ids,
                protocol: "http1".to_string(),
                content_type: raw_response_ct,
                request_size: request_size.clone(),
                start_time,
                timing_base: Some(timing_base),
                persistence_enabled: ctx.app_state.is_persistence_enabled(),
                tls_version: None,
                remote_addr: Some(peer_addr_str.to_string()),
                capture,
            },
            ctx.app_state.clone(),
            ctx.body_storage.clone(),
        );

        let builder = Response::builder().status(status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        return Ok(build_box_response(builder, wrapped.boxed()));
    }

    // 3. Deferred response-body decision: inspect actual `(status, headers, ct)`
    //    to decide whether matched rules actually rewrite this response's body!
    let original_resp_headers = parts.headers;
    let response_headers = headermap_to_flat(&original_resp_headers);
    let need_buffer = rules_require_response_body_for_response(
        &matched_rules,
        &uri,
        &method,
        &request_headers,
        &response_headers,
        status,
        raw_response_ct.as_deref(),
    );

    if !need_buffer {
        // Streaming response with header/status/delay rules only!
        prefetch_response_remote_resources(
            &ctx,
            &mut remote_resources,
            &matched_rules,
            &uri,
            &method,
            &request_headers,
            &response_headers,
            status,
            raw_response_ct.as_deref(),
        )
        .await;
        let resolve_ctx = ResolveCtx {
            store: Some(&ctx.app_state.values_store),
            ctx: Some(&values_ctx),
            remote_resources: Some(&remote_resources),
        };
        let response_modification = apply_response_rules_with_values(
            &matched_rules,
            &uri,
            &method,
            &request_headers,
            &response_headers,
            status,
            None,
            raw_response_ct.as_deref(),
            &resolve_ctx,
        );
        let final_status = response_modification.status_code.unwrap_or(status);
        let final_header_map: HeaderMap = build_forward_response_headers(
            &original_resp_headers,
            &response_headers,
            &response_modification,
            None,
        );
        let final_headers = if capture {
            headermap_to_flat(&final_header_map)
        } else {
            HashMap::new()
        };

        if let Some(delay_ms) = response_modification.delay_ms {
            tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
        }

        pending.hand_over();
        let wrapped = PassthroughCapturingBody::new(
            body,
            PassthroughMeta {
                request_id,
                timestamp,
                method: final_method_str,
                url: display_uri,
                host,
                path: display_path,
                request_headers,
                response_status: final_status,
                response_headers: final_headers,
                matched_rules: matched_rule_ids,
                protocol: "http1".to_string(),
                content_type: raw_response_ct,
                request_size: request_size.clone(),
                start_time,
                timing_base: Some(timing_base),
                persistence_enabled: ctx.app_state.is_persistence_enabled(),
                tls_version: None,
                remote_addr: Some(peer_addr_str.to_string()),
                capture,
            },
            ctx.app_state.clone(),
            ctx.body_storage.clone(),
        );

        let builder = Response::builder().status(final_status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        return Ok(build_box_response(builder, wrapped.boxed()));
    }

    // 4. Buffering path: collect body ONLY because a matched rule actually
    //    modifies this specific response's body (e.g. HTML under `debug://`).
    let response_body = match collect_body(body, MAX_BODY_SIZE).await {
        Ok(b) => b,
        Err(e) => {
            let error_duration = start_time.elapsed().as_millis() as u64;
            emit_error_event(
                &ctx,
                capture,
                &request_id,
                timestamp,
                &final_method_str,
                &display_uri,
                &host,
                &display_path,
                &request_headers,
                &matched_rule_ids,
                Some(&peer_addr_str),
                error_duration,
                &e.to_string(),
            );
            return Ok(error_response(
                502,
                ProxyErrorKind::Upstream,
                &e.to_string(),
            ));
        }
    };
    let response_content_type = raw_response_ct;

    prefetch_response_remote_resources(
        &ctx,
        &mut remote_resources,
        &matched_rules,
        &uri,
        &method,
        &request_headers,
        &response_headers,
        status,
        response_content_type.as_deref(),
    )
    .await;
    let resolve_ctx = ResolveCtx {
        store: Some(&ctx.app_state.values_store),
        ctx: Some(&values_ctx),
        remote_resources: Some(&remote_resources),
    };
    let finalized = super::direct_response::finalize_buffered_upstream_response(
        super::direct_response::BufferedUpstreamContext {
            app_state: &ctx.app_state,
            matched_rules: &matched_rules,
            original_url: &uri,
            original_method: &method,
            request_id: &request_id,
            timestamp,
            url: &display_uri,
            host: &host,
            path: &display_path,
            method: &final_method_str,
            request_headers: &request_headers,
            request_body: &body_to_send,
            upstream_status: status,
            original_resp_headers: &original_resp_headers,
            upstream_headers: &response_headers,
            raw_body: &response_body.data,
            response_content_type: response_content_type.as_deref(),
            resolve_ctx: &resolve_ctx,
            plugin: request_modification.plugin.as_ref(),
            force_res_write,
            debug_port: ctx.app_state.debug_port_fast(),
        },
    )
    .await;

    let final_size = finalized.body.len() as u64;
    let final_duration = start_time.elapsed().as_millis() as u64;
    let timing = timing_base.build_timing(start_time);

    if capture {
        let stored_body = CapturedBody {
            data: finalized.body.clone(),
            size: finalized.body.len(),
            truncated: response_body.truncated,
        };
        ctx.body_storage
            .store_response_body_sync(&request_id, stored_body.clone());
        ctx.app_state
            .persist_body(request_id.clone(), stored_body.capture_bytes(), false);

        ctx.app_state.emit_request_event_owned(CapturedRequestEvent {
            id: request_id.clone(),
            event_type: RequestEventType::Completed,
            data: CapturedRequestData {
                id: request_id,
                timestamp,
                method: final_method_str,
                url: display_uri,
                host,
                path: display_path,
                request_headers: Some(request_headers),
                response_status: Some(finalized.status),
                response_headers: Some(finalized.flat_headers.clone()),
                duration_ms: Some(final_duration),
                matched_rules: matched_rule_ids,
                protocol: "http1".to_string(),
                content_type: finalized.flat_headers.get("content-type").cloned(),
                request_size: request_size.load(Ordering::Relaxed),
                response_size: Some(final_size),
                remote_addr: Some(peer_addr_str.to_string()),
                timing: Some(timing),
                ..Default::default()
            },
        });
    }

    let builder = Response::builder().status(finalized.status);
    let builder = apply_owned_headers_to_response_builder(builder, finalized.headers);
    Ok(build_box_response(builder, response_body_at_speed(finalized.body, finalized.speed_kbps)))
}

/// Handle CONNECT request for HTTPS tunneling
async fn handle_connect(
    req: Request<Incoming>,
    request_id: &str,
    timestamp: i64,
    peer_addr: SocketAddr,
    ctx: Arc<ProxyContext>,
) -> ServiceResult {
    // Validate and extract hostname
    let host = match req.uri().host() {
        // `example.com.` is the same host as `example.com`.
        Some(h) if !h.is_empty() => h.trim_end_matches('.').to_string(),
        _ => {
            tracing::warn!("CONNECT request with missing or empty hostname");
            return Ok(error_response(
                400,
                ProxyErrorKind::Tunnel,
                "Missing hostname in CONNECT request",
            ));
        }
    };

    // Basic hostname validation (allow localhost, IPs, and valid domain names)
    if !is_valid_hostname(&host) {
        tracing::warn!("CONNECT request with invalid hostname: {}", host);
        return Ok(error_response(
            400,
            ProxyErrorKind::Tunnel,
            &format!("Invalid hostname: {}", host),
        ));
    }

    let port = req.uri().port_u16().unwrap_or(443);
    let client_ip = peer_addr.ip().to_string();

    // Speculatively warm upstream DNS immediately so it overlaps with the
    // 200 response flush + client TLS handshake RTT.
    ctx.dns_resolver.prefetch(&host);

    // Check CONNECT-level rules (`disable://intercept`, `disable://https`,
    // `enable://passthrough`, `enable://abort`, `disable://capture`).
    let connect_rules = ctx.rule_engine.match_request_with_client_ip(
        "CONNECT",
        &host,
        "/",
        "https",
        port,
        &HashMap::new(),
        Some(&client_ip),
    );
    let connect_mod = if !connect_rules.is_empty() {
        let connect_url = format!("https://{}:{}", host, port);
        apply_request_rules_with_values(
            &connect_rules,
            &connect_url,
            "CONNECT",
            &HashMap::new(),
            None,
            &ResolveCtx::disabled(),
        )
    } else {
        crate::rules::RequestModification::default()
    };

    let passthrough_tls =
        !connect_rules.is_empty() && crate::rules::should_passthrough_tls(&connect_mod);
    let tunnel = Tunnel {
        ctx: ctx.clone(),
        request_id: request_id.to_string(),
        timestamp,
        start_time: std::time::Instant::now(),
        host,
        port,
        client_addr: peer_addr,
        capture: connect_rules.is_empty() || crate::rules::capture_enabled(&connect_mod),
        matched_rules: connect_rules
            .iter()
            .map(|r| r.rule.raw_line.clone())
            .collect(),
        modification: connect_mod,
    };

    if !connect_rules.is_empty() && crate::rules::should_abort(&tunnel.modification) {
        tunnel.report_error(ABORTED_BY_RULE.to_string());
        return Err(ConnectionAborted);
    }

    let tunnel_url = format!("http://{}", tunnel.authority());
    if let Some(refusal) = ctx.refuse_target(&tunnel_url, &client_ip).await {
        return Ok(error_response(
            refusal.status,
            ProxyErrorKind::Tunnel,
            &refusal.message,
        ));
    }

    tracing::debug!(
        "CONNECT request to {} (passthrough={})",
        tunnel.authority(),
        passthrough_tls
    );

    let shutdown = ctx.shutdown.clone();
    tokio::spawn(async move {
        let run = async {
            if passthrough_tls {
                tunnel.pass_through(req).await
            } else {
                tunnel.intercept(req).await
            }
        };
        shutdown.run_until_cancelled(run).await;
    });

    // Return 200 Connection Established
    Ok(build_box_response(
        Response::builder().status(200),
        Empty::<Bytes>::new()
            .map_err(|_: std::convert::Infallible| unreachable!())
            .boxed(),
    ))
}

/// How long a client may stay silent after CONNECT before the tunnel is assumed
/// to carry a protocol in which the server speaks first (SMTP, MySQL, …).
const CLIENT_HELLO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// What the first bytes a client sends through a tunnel reveal.
#[derive(Debug, PartialEq, Eq)]
enum TunnelProtocol {
    Tls,
    Http,
    Other,
}

fn detect_tunnel_protocol(start: &[u8]) -> TunnelProtocol {
    const METHODS: [&[u8]; 8] = [
        b"GET ", b"POST ", b"PUT ", b"HEAD ", b"DELETE ", b"OPTIONS ", b"PATCH ", b"TRACE ",
    ];
    match start.first() {
        // TLS handshake record
        Some(0x16) => TunnelProtocol::Tls,
        Some(_)
            if METHODS
                .iter()
                .any(|m| m.starts_with(start) || start.starts_with(m)) =>
        {
            TunnelProtocol::Http
        }
        _ => TunnelProtocol::Other,
    }
}

/// A tunnel opened by a CONNECT request.
struct Tunnel {
    ctx: Arc<ProxyContext>,
    request_id: String,
    timestamp: i64,
    start_time: std::time::Instant,
    host: String,
    port: u16,
    client_addr: SocketAddr,
    capture: bool,
    matched_rules: Vec<String>,
    modification: RequestModification,
}

impl Tunnel {
    fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn report(&self, event_type: RequestEventType, outcome: CapturedRequestData) {
        if !self.capture {
            return;
        }
        self.ctx
            .app_state
            .emit_request_event_owned(CapturedRequestEvent {
                id: self.request_id.clone(),
                event_type,
                data: CapturedRequestData {
                    id: self.request_id.clone(),
                    timestamp: self.timestamp,
                    method: "CONNECT".to_string(),
                    url: self.authority(),
                    host: self.host.clone(),
                    path: "/".to_string(),
                    protocol: "tunnel".to_string(),
                    matched_rules: self.matched_rules.clone(),
                    remote_addr: Some(self.client_addr.to_string()),
                    ..outcome
                },
            });
    }

    fn report_error(&self, error: String) {
        tracing::debug!("Tunnel to {} failed: {}", self.authority(), error);
        self.report(
            RequestEventType::Error,
            CapturedRequestData {
                duration_ms: Some(self.start_time.elapsed().as_millis() as u64),
                error: Some(error),
                ..Default::default()
            },
        );
    }

    /// Connect to the server, honoring `proxy://` and `host://ip:port`.
    async fn connect_server(&self) -> Result<BoxedStream> {
        let (host, port) = match self.modification.target_host.as_deref().map(str::trim) {
            Some(target) if !is_url_mapping(target) => {
                let parsed = ForwardTarget::parse(target, "", "https")?;
                let port = if has_explicit_port(target) {
                    parsed.port
                } else {
                    self.port
                };
                (parsed.host, port)
            }
            _ => (self.host.clone(), self.port),
        };
        let dns = &self.ctx.dns_resolver;
        match &self.modification.upstream_proxy {
            Some(proxy) => open_tunnel(dns, proxy, &host, port).await,
            None => Ok(Box::new(
                dns.connect_tcp(&host, port, std::time::Duration::from_secs(30))
                    .await?,
            )),
        }
    }

    /// Forward the encrypted bytes without looking at them.
    async fn pass_through(&self, req: Request<Incoming>) {
        self.report(RequestEventType::Started, CapturedRequestData::default());
        let _pending = self.pending();
        // Connect while the client is still being told to go ahead.
        let (client, server) = tokio::join!(hyper::upgrade::on(req), self.connect_server());
        match client {
            Ok(client) => self.splice(TokioIo::new(client), server).await,
            Err(e) => self.report_error(e.to_string()),
        }
    }

    fn pending(&self) -> PendingRequest {
        PendingRequest::new(&self.ctx, self.capture, &self.request_id, self.start_time)
    }

    async fn splice(&self, mut client: impl Stream, server: Result<BoxedStream>) {
        let mut server = match server {
            Ok(server) => server,
            Err(e) => return self.report_error(e.to_string()),
        };
        match tokio::io::copy_bidirectional(&mut client, &mut server).await {
            Ok((sent, received)) => self.report(
                RequestEventType::Completed,
                CapturedRequestData {
                    response_status: Some(200),
                    duration_ms: Some(self.start_time.elapsed().as_millis() as u64),
                    request_size: sent,
                    response_size: Some(received),
                    ..Default::default()
                },
            ),
            Err(e) => self.report_error(e.to_string()),
        }
    }

    /// Decrypt TLS and handle the requests inside. Clients also tunnel plain
    /// HTTP (`ws://` in particular), and sometimes something else entirely.
    ///
    /// The tunnel itself only shows up in the capture list if it fails.
    async fn intercept(&self, req: Request<Incoming>) {
        let ca = self.ctx.ca.read().clone();
        // Sign the certificate while the client is still being told to go ahead.
        let (client, acceptor) = tokio::join!(
            hyper::upgrade::on(req),
            TlsAcceptor::get_or_create_async(ca, self.host.clone(), self.ctx.enable_http2)
        );
        let mut client = match client {
            Ok(client) => TokioIo::new(client),
            Err(e) => return tracing::debug!("CONNECT upgrade failed: {}", e),
        };

        let mut start = [0u8; 8];
        let read = tokio::time::timeout(CLIENT_HELLO_TIMEOUT, client.read(&mut start)).await;
        let start = match read {
            // Browsers open connections in advance and may never use them.
            Ok(Ok(0)) | Ok(Err(_)) => return,
            Ok(Ok(n)) => &start[..n],
            Err(_) => &[],
        };
        let protocol = detect_tunnel_protocol(start);
        let client = PrefixedStream::new(Bytes::copy_from_slice(start), client);

        match protocol {
            TunnelProtocol::Tls => {
                let acceptor = match acceptor {
                    Ok(acceptor) => acceptor,
                    Err(e) => return self.report_error(e.to_string()),
                };
                let tls = match acceptor.accept(client).await {
                    Ok(tls) => tls,
                    Err(e) => {
                        return self.report_error(format!(
                            "TLS handshake with the client failed, it may not trust the \
                             PostGate certificate: {e}"
                        ))
                    }
                };
                let client_ip = self.client_addr.ip().to_string();
                if let Err(e) =
                    tunnel_connection(tls, &self.host, self.port, self.ctx.clone(), client_ip).await
                {
                    tracing::debug!("Tunnel error for {}: {}", self.request_id, e);
                }
            }
            TunnelProtocol::Http => {
                let authority = if self.port == 80 {
                    self.host.clone()
                } else {
                    self.authority()
                };
                let served =
                    serve_plain_tunnel(client, authority, self.client_addr, self.ctx.clone());
                if let Err(e) = served.await {
                    tracing::debug!("Plain HTTP tunnel to {} ended: {}", self.authority(), e);
                }
            }
            TunnelProtocol::Other => {
                self.report(RequestEventType::Started, CapturedRequestData::default());
                let _pending = self.pending();
                self.splice(client, self.connect_server().await).await;
            }
        }
    }
}

/// Handle unencrypted HTTP requests sent through a tunnel to `authority`.
///
/// Returns a boxed future because `handle_request` can lead back here.
fn serve_plain_tunnel(
    stream: impl Stream + 'static,
    authority: String,
    client_addr: SocketAddr,
    ctx: Arc<ProxyContext>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = hyper::Result<()>> + Send>> {
    let client_ip: Arc<str> = Arc::from(client_addr.ip().to_string());
    let client_addr_str: Arc<str> = Arc::from(client_addr.to_string());
    let connection = http1::Builder::new()
        .preserve_header_case(true)
        .title_case_headers(true)
        .serve_connection(
            TokioIo::new(stream),
            service_fn(move |mut req: Request<Incoming>| {
                // Inside the tunnel only the path is sent.
                if req.uri().authority().is_none() {
                    let path = req.uri().path_and_query().map_or("/", |pq| pq.as_str());
                    if let Ok(uri) = format!("http://{authority}{path}").parse() {
                        *req.uri_mut() = uri;
                    }
                }
                handle_request(
                    req,
                    client_addr,
                    Arc::clone(&client_ip),
                    Arc::clone(&client_addr_str),
                    ctx.clone(),
                )
            }),
        )
        .with_upgrades();
    Box::pin(connection)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn prefetch_response_remote_resources(
    ctx: &ProxyContext,
    remote_resources: &mut ResolvedResources,
    matched_rules: &[MatchedRule],
    url: &str,
    method: &str,
    request_headers: &HashMap<String, String>,
    response_headers: &HashMap<String, String>,
    status_code: u16,
    content_type: Option<&str>,
) {
    remote_resources.extend(
        ctx.remote_resource_cache
            .fetch_all(
                &ctx.upstream_client,
                &remote_resource_urls_for_response_context(
                    matched_rules,
                    url,
                    method,
                    request_headers,
                    response_headers,
                    status_code,
                    content_type,
                ),
            )
            .await,
    );
}

/// Extract query parameters from URL
fn extract_query_params(uri: &str) -> HashMap<String, String> {
    url::Url::parse(uri)
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn path_and_query_from_url(uri: &str) -> Option<String> {
    let url = url::Url::parse(uri).ok()?;
    let mut path = url.path().to_string();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    Some(path)
}

/// Extract host from request
fn extract_host(req: &Request<Incoming>) -> String {
    req.uri().host().map(|h| h.to_string()).unwrap_or_else(|| {
        let authority = req
            .headers()
            .get("host")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("unknown");
        extract_authority_host(authority)
    })
}

fn extract_authority_host(authority: &str) -> String {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((host, _)) = rest.split_once(']') {
            return host.to_string();
        }
    }

    if let Some((host, port)) = authority.rsplit_once(':') {
        if port.chars().all(|c| c.is_ascii_digit()) {
            return host.to_string();
        }
    }

    authority.to_string()
}

fn extract_port(req: &Request<Incoming>, default_port: u16) -> u16 {
    req.uri()
        .port_u16()
        .or_else(|| {
            req.headers()
                .get("host")
                .and_then(|h| h.to_str().ok())
                .and_then(extract_authority_port)
        })
        .unwrap_or(default_port)
}

fn extract_authority_port(authority: &str) -> Option<u16> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (_, port) = rest.split_once("]:")?;
        return port.parse().ok();
    }

    let (_, port) = authority.rsplit_once(':')?;
    if port.chars().all(|c| c.is_ascii_digit()) {
        port.parse().ok()
    } else {
        None
    }
}

/// Whether a CONNECT host can be a host name or IP address. This only rejects
/// garbage: names in private networks break the rules for public ones, for
/// example by using underscores.
fn is_valid_hostname(host: &str) -> bool {
    if strip_brackets(host).parse::<IpAddr>().is_ok() {
        return true;
    }
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

/// Create an error response
fn error_response(
    status: u16,
    kind: ProxyErrorKind,
    message: &str,
) -> Response<BoxBody<Bytes, hyper::Error>> {
    let body = crate::proxy::error_page::html_error_body(status, kind, message);
    let headers = crate::proxy::error_page::html_error_headers(body.len());
    let mut builder =
        Response::builder().status(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY));
    for (key, value) in headers {
        builder = builder.header(key, value);
    }
    build_box_response(builder, Full::new(body).map_err(|_| unreachable!()).boxed())
}

/// Emit an error event (honoring `disable://capture` and preserving `matched_rules`)
#[allow(clippy::too_many_arguments)]
fn emit_error_event(
    ctx: &ProxyContext,
    capture: bool,
    request_id: &str,
    timestamp: i64,
    method: &str,
    url: &str,
    host: &str,
    path: &str,
    request_headers: &HashMap<String, String>,
    matched_rules: &[String],
    remote_addr: Option<&str>,
    duration: u64,
    error: &str,
) {
    if !capture {
        return;
    }
    ctx.app_state.emit_request_event(&CapturedRequestEvent {
        id: request_id.to_string(),
        event_type: RequestEventType::Error,
        data: CapturedRequestData {
            id: request_id.to_string(),
            timestamp,
            method: method.to_string(),
            url: url.to_string(),
            host: host.to_string(),
            path: path.to_string(),
            request_headers: Some(request_headers.clone()),
            duration_ms: Some(duration),
            matched_rules: matched_rules.to_vec(),
            protocol: "http1".to_string(),
            error: Some(error.to_string()),
            remote_addr: remote_addr.map(str::to_owned),
            ..Default::default()
        },
    });
}

/// A WebSocket handshake request and where it came from.
pub(crate) struct WebSocketRequest<'a> {
    pub request_id: String,
    pub timestamp: i64,
    pub host: &'a str,
    pub path: &'a str,
    pub port: u16,
    pub secure: bool,
    pub headers: &'a HashMap<String, String>,
    pub client_ip: &'a str,
    pub remote_addr: String,
    pub tls_version: Option<String>,
}

/// Handle WebSocket upgrade request
pub(crate) async fn handle_websocket_upgrade(
    req: Request<Incoming>,
    ws: WebSocketRequest<'_>,
    ctx: &ProxyContext,
) -> ServiceResult {
    let start_time = std::time::Instant::now();
    let method = req.method().to_string();
    let base_url = websocket::build_ws_url(ws.host, ws.port, ws.path, ws.secure);
    let scheme = if ws.secure { "wss" } else { "ws" };
    let matched_rules = ctx.rule_engine.match_request_with_client_ip(
        &method,
        ws.host,
        ws.path,
        scheme,
        ws.port,
        ws.headers,
        Some(ws.client_ip),
    );

    let query_map = build_query_map(&base_url);
    let cookie_map = build_cookie_map(ws.headers);
    let values_ctx = RequestCtx {
        url: &base_url,
        method: &method,
        client_ip: ws.client_ip,
        req_headers: ws.headers,
        query: &query_map,
        req_cookies: &cookie_map,
        now_ms: ws.timestamp,
        response: None,
    };
    let mut remote_resources = ResolvedResources::new();
    let mut modification = if matched_rules.is_empty() {
        RequestModification::default()
    } else {
        let _ = ctx.app_state.ensure_values_loaded().await;
        remote_resources = ctx
            .remote_resource_cache
            .fetch_all(
                &ctx.upstream_client,
                &remote_resource_urls_for_request(&matched_rules),
            )
            .await;
        apply_request_rules_with_values(
            &matched_rules,
            &base_url,
            &method,
            ws.headers,
            None,
            &ResolveCtx {
                store: Some(&ctx.app_state.values_store),
                ctx: Some(&values_ctx),
                remote_resources: Some(&remote_resources),
            },
        )
    };

    let mut meta = websocket::WebSocketCaptureMeta {
        request_id: ws.request_id,
        timestamp: ws.timestamp,
        method: method.clone(),
        url: base_url.clone(),
        host: ws.host.to_string(),
        path: ws.path.to_string(),
        request_headers: ws.headers.clone(),
        matched_rules: matched_rules
            .iter()
            .map(|r| r.rule.raw_line.clone())
            .collect(),
        tls_version: ws.tls_version,
        remote_addr: Some(ws.remote_addr),
        capture: matched_rules.is_empty() || crate::rules::capture_enabled(&modification),
        response_headers: HashMap::new(),
    };
    let report_error = |meta: &websocket::WebSocketCaptureMeta, message: &str| {
        if meta.capture {
            let duration = start_time.elapsed().as_millis() as u64;
            websocket::emit_error(&ctx.app_state, meta, message, duration);
        }
    };

    if !matched_rules.is_empty() && crate::rules::should_abort(&modification) {
        report_error(&meta, ABORTED_BY_RULE);
        return Err(ConnectionAborted);
    }

    if let Some(delay_ms) = modification.delay_ms {
        tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
    }

    // `statusCode://`, `file://`, … answer instead of the WebSocket server.
    if let Some(direct) = modification.short_circuit.take() {
        let response = super::direct_response::finalize_direct_response(
            super::direct_response::DirectResponseContext {
                matched_rules: &matched_rules,
                original_url: &base_url,
                original_method: &method,
                method: &method,
                request_headers: ws.headers,
                status: direct.status,
                response_headers: direct.headers,
                body: direct.body,
                resolve_ctx: &ResolveCtx {
                    store: Some(&ctx.app_state.values_store),
                    ctx: Some(&values_ctx),
                    remote_resources: Some(&remote_resources),
                },
                force_res_write: is_enabled(&modification, feature::FORCE_RES_WRITE),
                debug_port: ctx.app_state.debug_port_fast(),
            },
        )
        .await;
        if meta.capture {
            websocket::emit_rejected(
                &ctx.app_state,
                &meta,
                response.status,
                response.flat_headers,
                &response.body,
                start_time.elapsed().as_millis() as u64,
            );
        }
        let builder = Response::builder().status(response.status);
        let builder = apply_owned_headers_to_response_builder(builder, response.headers);
        return Ok(build_box_response(
            builder,
            response_body_at_speed(response.body, response.speed_kbps),
        ));
    }

    let target = match resolve_upstream_target(&base_url, ws.host, ws.port, scheme, &modification) {
        Ok(mut target) => {
            if let Some(rest) = target.url.strip_prefix("http") {
                target.url = format!("ws{}", rest);
            }
            target
        }
        Err(e) => {
            let message = e.to_string();
            report_error(&meta, &message);
            return Ok(error_response(502, ProxyErrorKind::Request, &message));
        }
    };

    if let Some(refusal) = ctx.refuse_target(&target.url, ws.client_ip).await {
        report_error(&meta, &refusal.message);
        return Ok(error_response(
            refusal.status,
            ProxyErrorKind::Request,
            &refusal.message,
        ));
    }

    let forward_headers = if matched_rules.is_empty() {
        req.headers().clone()
    } else {
        build_forward_request_headers(
            req.headers(),
            ws.headers,
            &modification.headers,
            &modification.headers_to_remove,
            target.host_header.as_deref(),
        )
    };
    if let Some(path) = path_and_query_from_url(&target.url) {
        meta.path = path;
    }
    if let Some(host) = url::Url::parse(&target.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
    {
        meta.host = host;
    }
    meta.url = target.url.clone();
    meta.request_headers = headermap_to_flat(&forward_headers);

    match websocket::handle_hyper_upgrade(
        req,
        target.url,
        forward_headers,
        websocket::WsUpstream {
            dns: &ctx.dns_resolver,
            host_override: target.host_override,
            proxy: modification.upstream_proxy.as_ref(),
            timeout_ms: modification.timeout_ms,
            shutdown: ctx.shutdown.clone(),
        },
        ctx.app_state.clone(),
        meta,
    )
    .await
    {
        Ok(response) => Ok(response),
        Err(e) => Ok(error_response(
            upstream_error_status(&e),
            ProxyErrorKind::Upstream,
            &e.to_string(),
        )),
    }
}

// ==================== SSE Capturing Body ====================

use hyper::body::{Body, Frame, SizeHint};
use std::pin::Pin;
use std::task::{Context, Poll};

/// Metadata emitted on `RequestEventType::Completed` / `Error` when an SSE stream ends.
pub(crate) struct SseCompleteMeta {
    pub timestamp: i64,
    pub method: String,
    pub url: String,
    pub host: String,
    pub path: String,
    pub request_headers: HashMap<String, String>,
    pub response_status: u16,
    pub response_headers: HashMap<String, String>,
    pub matched_rules: Vec<String>,
    pub content_type: Option<String>,
    pub request_size: Arc<AtomicU64>,
    pub tls_version: Option<String>,
    pub remote_addr: Option<String>,
    pub request_start: std::time::Instant,
}

/// A body wrapper that captures SSE events as data flows through
pub(crate) struct SseCapturingBody {
    inner: Incoming,
    connection_id: String,
    app_state: Arc<AppState>,
    capture: bool,
    complete_meta: Option<SseCompleteMeta>,
    parser: sse::SseParser,
    message_count: u64,
    total_bytes: u64,
    start_time: std::time::Instant,
    ended: bool,
}

impl SseCapturingBody {
    pub(crate) fn new_with_meta(
        inner: Incoming,
        connection_id: String,
        app_state: Arc<AppState>,
        capture: bool,
        complete_meta: Option<SseCompleteMeta>,
    ) -> Self {
        let encoding = complete_meta
            .as_ref()
            .and_then(|meta| meta.response_headers.get("content-encoding"));
        Self {
            parser: sse::SseParser::with_encoding(encoding.map(String::as_str)),
            inner,
            connection_id,
            app_state,
            capture,
            complete_meta,
            message_count: 0,
            total_bytes: 0,
            start_time: std::time::Instant::now(),
            ended: false,
        }
    }

    fn finish_stream(&mut self, error: Option<String>) {
        if self.ended {
            return;
        }
        self.ended = true;
        if !self.capture {
            return;
        }
        self.app_state
            .emit_stream_ended(&crate::state::StreamEndedEvent {
                connection_id: self.connection_id.clone(),
                message_count: self.message_count,
                total_bytes: self.total_bytes,
                duration_ms: self.start_time.elapsed().as_millis() as u64,
                close_reason: error.clone(),
            });

        if let Some(meta) = self.complete_meta.take() {
            let event_type = if error.is_some() {
                RequestEventType::Error
            } else {
                RequestEventType::Completed
            };
            self.app_state.emit_request_event_owned(CapturedRequestEvent {
                id: self.connection_id.clone(),
                event_type,
                data: CapturedRequestData {
                    id: self.connection_id.clone(),
                    timestamp: meta.timestamp,
                    method: meta.method,
                    url: meta.url,
                    host: meta.host,
                    path: meta.path,
                    request_headers: Some(meta.request_headers),
                    response_status: Some(meta.response_status),
                    response_headers: Some(meta.response_headers),
                    duration_ms: Some(meta.request_start.elapsed().as_millis() as u64),
                    matched_rules: meta.matched_rules,
                    protocol: "sse".to_string(),
                    content_type: meta.content_type,
                    request_size: meta.request_size.load(Ordering::Relaxed),
                    response_size: Some(self.total_bytes),
                    error,
                    tls_version: meta.tls_version,
                    remote_addr: meta.remote_addr,
                    ..Default::default()
                },
            });
        }
    }
}

impl Body for SseCapturingBody {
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
                    let chunk = data.clone();
                    self.total_bytes += chunk.len() as u64;

                    if !self.capture {
                        return Poll::Ready(Some(Ok(frame)));
                    }

                    // Parse SSE events from the chunk
                    let events = self.parser.feed(&chunk);
                    for event in events {
                        self.message_count += 1;

                        let event_data = if let Some(ref event_type) = event.event_type {
                            format!("event: {}\ndata: {}", event_type, event.data)
                        } else {
                            event.data.clone()
                        };

                        let stream_msg = crate::state::StreamMessage {
                            id: uuid::Uuid::new_v4().to_string(),
                            timestamp: chrono::Utc::now().timestamp_millis(),
                            direction: crate::state::StreamDirection::Inbound,
                            message_type: crate::state::StreamMessageType::SseEvent,
                            data: event_data,
                            is_base64: false,
                            size: event.data.len(),
                        };

                        self.app_state
                            .emit_stream_message(&crate::state::StreamMessageEvent {
                                connection_id: self.connection_id.clone(),
                                message: stream_msg,
                            });
                    }
                }

                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(e))) => {
                self.finish_stream(Some(e.to_string()));
                Poll::Ready(Some(std::result::Result::Err(e)))
            }
            Poll::Ready(None) => {
                self.finish_stream(None);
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

impl Drop for SseCapturingBody {
    fn drop(&mut self) {
        self.finish_stream(None);
    }
}

// Passthrough streaming body lives in proxy/passthrough.rs — shared across
// h1, h1-over-TLS and h2 code paths.

/// Helpers reused by `tunnel.rs` for whistle `{name}` reference resolution.
pub mod tunnel_value_helpers {
    use std::collections::HashMap;

    /// Parse `?foo=bar&baz=qux` out of a URL into a flat map.
    pub fn query_map(url: &str) -> HashMap<String, String> {
        super::build_query_map(url)
    }

    /// Parse a `Cookie:` header into a flat map.
    pub fn cookie_map(headers: &HashMap<String, String>) -> HashMap<String, String> {
        super::build_cookie_map(headers)
    }
}

/// Parse `?foo=bar&baz=qux` out of a URL into a flat map used by the values
/// template interpolator (`${query.foo}`).
fn build_query_map(url: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(qs) = url.split_once('?').map(|(_, q)| q) {
        let qs = qs.split('#').next().unwrap_or(qs);
        for pair in qs.split('&').filter(|s| !s.is_empty()) {
            match pair.split_once('=') {
                Some((k, v)) => {
                    map.insert(
                        urlencoding::decode(k)
                            .map(|s| s.into_owned())
                            .unwrap_or_else(|_| k.to_string()),
                        urlencoding::decode(v)
                            .map(|s| s.into_owned())
                            .unwrap_or_else(|_| v.to_string()),
                    );
                }
                None => {
                    map.insert(pair.to_string(), String::new());
                }
            }
        }
    }
    map
}

/// Parse a `Cookie:` header into a flat map (`${reqCookie.session}`).
fn build_cookie_map(headers: &HashMap<String, String>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(raw) = headers.get("cookie") {
        for pair in raw.split(';') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            match pair.split_once('=') {
                Some((k, v)) => {
                    map.insert(k.trim().to_string(), v.trim().to_string());
                }
                None => {
                    map.insert(pair.to_string(), String::new());
                }
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(url: &str, target: &str, host_header: Option<&str>) -> ResolvedUpstreamTarget {
        let parsed = url::Url::parse(url).unwrap();
        let modification = RequestModification {
            target_host: Some(target.to_string()),
            remaining_path: Some("/p?q=1".to_string()),
            host_header: host_header.map(str::to_string),
            ..Default::default()
        };
        resolve_upstream_target(
            url,
            parsed.host_str().unwrap(),
            parsed.port_or_known_default().unwrap(),
            parsed.scheme(),
            &modification,
        )
        .unwrap()
    }

    #[test]
    fn host_rule_keeps_the_original_host_header() {
        // Also for a dev server on this machine listening on another port.
        for target in ["127.0.0.1:3000", "10.0.0.1:3000", "localhost:3000"] {
            let resolved = resolve("http://example.com/p?q=1", target, None);
            assert_eq!(resolved.url, format!("http://{target}/p?q=1"));
            assert_eq!(resolved.host_header.as_deref(), Some("example.com"));
            assert_eq!(resolved.host_override, None);
        }
        let resolved = resolve("http://example.com:8080/p?q=1", "10.0.0.1", None);
        assert_eq!(resolved.url, "http://10.0.0.1:8080/p?q=1");
        assert_eq!(resolved.host_header.as_deref(), Some("example.com:8080"));
    }

    #[test]
    fn host_rule_on_https_only_changes_the_connection() {
        for target in ["10.0.0.1", "backend.internal"] {
            let resolved = resolve("https://example.com:8443/p?q=1", target, None);
            assert_eq!(resolved.url, "https://example.com:8443/p?q=1");
            assert_eq!(
                resolved.host_override,
                Some(HostOverride {
                    host: "example.com".into(),
                    target: target.into()
                })
            );
        }
    }

    #[test]
    fn url_mapping_uses_the_host_of_the_target() {
        let resolved = resolve("http://example.com/p?q=1", "http://127.0.0.1:3000", None);
        assert_eq!(resolved.url, "http://127.0.0.1:3000/p?q=1");
        assert_eq!(resolved.host_header, None);
        // … unless a rule says otherwise.
        let resolved = resolve(
            "https://example.com/p?q=1",
            "https://backend.internal",
            Some("example.com"),
        );
        assert_eq!(resolved.host_header.as_deref(), Some("example.com"));
    }

    #[test]
    fn tunnel_protocol_is_detected_from_the_first_bytes() {
        assert_eq!(detect_tunnel_protocol(&[0x16, 3, 1]), TunnelProtocol::Tls);
        for start in [&b"GET / HT"[..], b"OPTIONS ", b"G"] {
            assert_eq!(detect_tunnel_protocol(start), TunnelProtocol::Http);
        }
        for start in [&b""[..], b"SSH-2.0-", b"GETX"] {
            assert_eq!(detect_tunnel_protocol(start), TunnelProtocol::Other);
        }
    }

    #[test]
    fn hostnames_of_private_networks_are_valid() {
        for host in ["localhost", "my_service.internal", "a-.b", "10.0.0.1", "[::1]"] {
            assert!(is_valid_hostname(host), "{host}");
        }
        for host in ["", "a..b", "a b", "a/b", "[::1"] {
            assert!(!is_valid_hostname(host), "{host}");
        }
    }
}
