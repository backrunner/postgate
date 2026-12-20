use crate::cert::CertificateAuthority;
use crate::error::{PostGateError, Result};
use crate::plugin::{PluginRequest, PluginRequestContext};
use crate::proxy::body::{collect_body, CapturedBody, RequestCapturingBody, MAX_BODY_SIZE};
use crate::proxy::error_page::ProxyErrorKind;
use crate::proxy::headers::{
    apply_headers_to_response_builder, apply_owned_headers_to_response_builder,
    build_forward_request_headers_with_host, build_forward_response_headers, headermap_to_flat,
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
    rules_may_short_circuit_request, rules_may_use_values, rules_require_request_body,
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
use tokio::net::TcpStream;
use uuid::Uuid;

use super::dns::{CachingDnsResolver, DNS_HOST_OVERRIDE};
use super::forward::{apply_request_url_modifications, ForwardTarget};
use super::passthrough::{PassthroughCapturingBody, PassthroughMeta, PassthroughTimingBase};
use super::resource::RemoteResourceCache;
use super::tls::TlsAcceptor;
use super::tunnel::tunnel_connection;
use super::upstream::{SharedClient, UpstreamTimingSample, UPSTREAM_TIMING};

/// Context passed through the proxy pipeline
pub struct ProxyContext {
    pub ca: parking_lot::RwLock<Arc<CertificateAuthority>>,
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
}

/// Resolved upstream URL plus optional `/etc/hosts`-style DNS / `Host` header overrides.
pub(crate) struct ResolvedUpstreamTarget {
    pub url: String,
    pub dns_override: Option<(String, IpAddr)>,
    pub fallback_host_header: Option<String>,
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
            dns_override: None,
            fallback_host_header: None,
        });
    }

    let mut dns_override = None;
    let mut fallback_host_header = None;

    let base_url = if let Some(raw_target) = &modification.target_host {
        let remaining_path = modification.remaining_path.as_deref().unwrap_or("");
        let ft = ForwardTarget::parse(raw_target, remaining_path, original_scheme)?;

        let orig_bare = original_host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(original_host);
        let orig_is_domain =
            !orig_bare.is_empty() && orig_bare != "unknown" && orig_bare.parse::<IpAddr>().is_err();
        let is_bare_ip_rule = !raw_target.trim().contains("://");

        if is_bare_ip_rule && orig_is_domain {
            if let Some(ip) = ft.target_ip() {
                if matches!(ft.scheme.as_str(), "https" | "wss") {
                    // Keep the domain in the URL so TLS SNI, X.509 cert validation,
                    // and HTTP/2 `:authority` stay on `original_host`, while DNS
                    // routes the TCP socket to `ip`.
                    dns_override = Some((original_host.to_string(), ip));
                    let domain_ft = ForwardTarget {
                        host: original_host.to_string(),
                        ..ft
                    };
                    domain_ft.build_url()
                } else {
                    if !ip.is_loopback() || ft.port == original_port {
                        let default_port = if matches!(original_scheme, "https" | "wss") {
                            443
                        } else {
                            80
                        };
                        fallback_host_header = Some(if original_port == default_port {
                            original_host.to_string()
                        } else {
                            format!("{}:{}", original_host, original_port)
                        });
                    }
                    ft.build_url()
                }
            } else {
                ft.build_url()
            }
        } else {
            ft.build_url()
        }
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
        dns_override,
        fallback_host_header,
    })
}

/// Detect requests whose target resolves directly back to PostGate's own
/// listener port on loopback (preventing recursive proxy connection bombs).
pub(crate) fn is_self_proxy_loop(target_url: &str, listen_port: u16) -> bool {
    if listen_port == 0 {
        return false;
    }
    let Ok(parsed) = url::Url::parse(target_url) else {
        return false;
    };
    if parsed.port_or_known_default() != Some(listen_port) {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost")
        || matches!(bare, "127.0.0.1" | "::1" | "0.0.0.0" | "::")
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
) -> std::result::Result<Response<BoxBody<Bytes, hyper::Error>>, hyper::Error> {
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

    // Check if this is a WebSocket upgrade request
    if websocket::is_websocket_upgrade(&request_headers) {
        let original_request_headers = req.headers().clone();
        return handle_websocket_upgrade(
            req,
            &request_id,
            timestamp,
            &host,
            &path,
            port,
            matches!(protocol.as_str(), "https" | "wss"),
            &original_request_headers,
            &request_headers,
            peer_addr,
            ctx,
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
    };

    // `enable://abort` — tear down the connection without a normal response.
    // Maps to whistle's abort feature, used to simulate peer resets during
    // testing. We send `Connection: close` with an empty body and 444; hyper
    // then closes the TCP connection after flushing.
    if has_matched_rules && crate::rules::should_abort(&request_modification) {
        tracing::debug!("abort:// matched for {}; closing connection", uri);
        return Ok(build_box_response(
            Response::builder()
                .status(444) // nginx convention: "no response"
                .header("connection", "close"),
            Empty::<Bytes>::new()
                .map_err(|_: std::convert::Infallible| unreachable!())
                .boxed(),
        ));
    }

    let capture = !has_matched_rules || crate::rules::capture_enabled(&request_modification);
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
    let (target_uri, dns_override, fallback_host_header) = match &resolved_target {
        Ok(rt) => (
            rt.url.clone(),
            rt.dns_override.clone(),
            rt.fallback_host_header.clone(),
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
    let target_is_plain_http = target_uri.starts_with("http://");

    // Build the outgoing request headers: when no rules matched (or matched
    // rules did not alter request headers), strip hop-by-hop headers in place
    // without cloning `parts.headers`!
    let forward_header_map: HeaderMap = if has_matched_rules {
        build_forward_request_headers_with_host(
            &parts.headers,
            &request_headers,
            &request_modification.headers,
            &request_modification.headers_to_remove,
            target_is_plain_http,
            fallback_host_header.as_deref(),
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
    if let (true, Some(request_body)) = (capture, request_body.as_ref()) {
        if request_body.size > 0 {
            ctx.body_storage
                .store_request_body_sync(&request_id, request_body.clone());
            ctx.app_state
                .persist_body(request_id.clone(), request_body.capture_bytes(), true);
        }
    }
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

    // Handle short-circuit responses (e.g., redirect, file, statusCode)
    if let Some(short_circuit) = request_modification.short_circuit {
        let response_headers = short_circuit.headers;
        let response_content_type = response_headers.get("content-type").cloned();
        prefetch_response_remote_resources(
            &ctx,
            &mut remote_resources,
            &matched_rules,
            &display_uri,
            &final_method_str,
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
                url: &display_uri,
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
            Full::new(final_response.body)
                .map_err(|_| unreachable!())
                .boxed(),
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
                    &display_uri,
                    &final_method_str,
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
                        url: &display_uri,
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
                    Full::new(final_response.body)
                        .map_err(|_| unreachable!())
                        .boxed(),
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

    if is_self_proxy_loop(&target_uri, ctx.listen_port.load(Ordering::Relaxed)) {
        let loop_msg = format!(
            "Proxy loop detected: target '{}' resolves back to PostGate listener port",
            target_uri
        );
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
            &loop_msg,
        );
        return Ok(error_response(508, ProxyErrorKind::Request, &loop_msg));
    }

    // Apply request delay if specified
    if let Some(delay_ms) = request_modification.delay_ms {
        tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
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
        if let Some(ref proxy) = request_modification.upstream_proxy {
            super::upstream::forward_stream_via_proxy(
                &ctx.upstream_client,
                final_method.clone(),
                &target_uri,
                &forward_header_map,
                outgoing_body,
                proxy,
                request_modification.timeout_ms,
            )
            .await
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.to_string().into() })
        } else {
            let mut new_req = Request::builder()
                .method(final_method.clone())
                .uri(&target_uri);
            if let Some(dst) = new_req.headers_mut() {
                *dst = forward_header_map;
            }
            let req = new_req
                .body(outgoing_body)
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
            let req_fut = ctx.upstream_client.request(req);
            let resp = match request_modification.timeout_ms {
                Some(ms) => {
                    match tokio::time::timeout(std::time::Duration::from_millis(ms), req_fut).await
                    {
                        Ok(r) => r.map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {
                            Box::new(e)
                        })?,
                        Err(_) => {
                            return Err(format!("Upstream request timed out after {} ms", ms).into());
                        }
                    }
                }
                None => req_fut
                    .await
                    .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?,
            };
            Ok(resp.into_parts())
        }
    };
    let stream_response = if let Some(ov) = dns_override {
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
                502,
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
                &display_uri,
                &final_method_str,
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
        &display_uri,
        &final_method_str,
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
            &display_uri,
            &final_method_str,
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
            &display_uri,
            &final_method_str,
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
        &display_uri,
        &final_method_str,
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
    let outgoing_resp_body: BoxBody<Bytes, hyper::Error> =
        if let Some(kbps) = finalized.speed_kbps {
            ThrottledBody::new(finalized.body, ThrottleConfig::from_kbps(kbps))
                .map_err(|_: std::convert::Infallible| unreachable!())
                .boxed()
        } else {
            Full::new(finalized.body)
                .map_err(|_| unreachable!())
                .boxed()
        };
    Ok(build_box_response(builder, outgoing_resp_body))
}

/// Handle CONNECT request for HTTPS tunneling
async fn handle_connect(
    req: Request<Incoming>,
    request_id: &str,
    timestamp: i64,
    peer_addr: SocketAddr,
    ctx: Arc<ProxyContext>,
) -> std::result::Result<Response<BoxBody<Bytes, hyper::Error>>, hyper::Error> {
    // Validate and extract hostname
    let host = match req.uri().host() {
        Some(h) if !h.is_empty() => h.to_string(),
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

    if !connect_rules.is_empty() && crate::rules::should_abort(&connect_mod) {
        return Ok(build_box_response(
            Response::builder()
                .status(444)
                .header("connection", "close"),
            Empty::<Bytes>::new()
                .map_err(|_: std::convert::Infallible| unreachable!())
                .boxed(),
        ));
    }

    let passthrough_tls =
        !connect_rules.is_empty() && crate::rules::should_passthrough_tls(&connect_mod);
    let capture = connect_rules.is_empty() || crate::rules::capture_enabled(&connect_mod);
    let connect_url = format!("{}:{}", host, port);
    if is_self_proxy_loop(
        &format!("http://{}", connect_url),
        ctx.listen_port.load(Ordering::Relaxed),
    ) {
        return Ok(error_response(
            508,
            ProxyErrorKind::Tunnel,
            "CONNECT loop detected: target resolves back to PostGate listener port",
        ));
    }

    tracing::debug!(
        "CONNECT request to {}:{} (passthrough={})",
        host,
        port,
        passthrough_tls
    );

    // Emit started event for passthrough tunnels only; MITM tunnels emit full
    // decrypted inner HTTPS/H2/WSS requests (and surface tunnel errors if TLS
    // handshake fails), preventing orphan forever-Pending CONNECT spinners.
    let peer_addr_string = peer_addr.to_string();
    if capture && passthrough_tls {
        ctx.app_state.emit_request_event_owned(CapturedRequestEvent {
            id: request_id.to_string(),
            event_type: RequestEventType::Started,
            data: CapturedRequestData {
                id: request_id.to_string(),
                timestamp,
                method: "CONNECT".to_string(),
                url: connect_url.clone(),
                host: host.clone(),
                path: "/".to_string(),
                protocol: "tunnel".to_string(),
                remote_addr: Some(peer_addr_string.clone()),
                ..Default::default()
            },
        });
    }

    let ca = ctx.ca.read().clone();
    let request_id = request_id.to_string();
    let ctx_clone = ctx.clone();

    if passthrough_tls {
        // Zero-MITM raw TCP passthrough tunnel: start upstream TCP connect
        // concurrently with HTTP upgrade, then splice raw encrypted bytes.
        tokio::task::spawn(async move {
            let start = std::time::Instant::now();
            let (upgrade_res, upstream_res) = tokio::join!(
                hyper::upgrade::on(req),
                ctx_clone
                    .dns_resolver
                    .connect_tcp(&host, port, std::time::Duration::from_secs(30))
            );
            match (upgrade_res, upstream_res) {
                (Ok(upgraded), Ok(mut upstream)) => {
                    let mut client_io = TokioIo::new(upgraded);
                    match tokio::io::copy_bidirectional(&mut client_io, &mut upstream).await {
                        Ok((tx, rx)) => {
                            if capture {
                                ctx_clone.app_state.emit_request_event_owned(
                                    CapturedRequestEvent {
                                        id: request_id.clone(),
                                        event_type: RequestEventType::Completed,
                                        data: CapturedRequestData {
                                            id: request_id,
                                            timestamp,
                                            method: "CONNECT".to_string(),
                                            url: connect_url,
                                            host,
                                            path: "/".to_string(),
                                            response_status: Some(200),
                                            duration_ms: Some(start.elapsed().as_millis() as u64),
                                            protocol: "tunnel".to_string(),
                                            request_size: tx,
                                            response_size: Some(rx),
                                            remote_addr: Some(peer_addr_string),
                                            ..Default::default()
                                        },
                                    },
                                );
                            }
                        }
                        Err(e) => {
                            tracing::debug!("Passthrough tunnel ended for {}: {}", request_id, e);
                            if capture {
                                ctx_clone.app_state.emit_request_event_owned(
                                    CapturedRequestEvent {
                                        id: request_id.clone(),
                                        event_type: RequestEventType::Error,
                                        data: CapturedRequestData {
                                            id: request_id,
                                            timestamp,
                                            method: "CONNECT".to_string(),
                                            url: connect_url,
                                            host,
                                            path: "/".to_string(),
                                            duration_ms: Some(start.elapsed().as_millis() as u64),
                                            protocol: "tunnel".to_string(),
                                            error: Some(e.to_string()),
                                            remote_addr: Some(peer_addr_string),
                                            ..Default::default()
                                        },
                                    },
                                );
                            }
                        }
                    }
                }
                (Err(e), _) => {
                    tracing::error!("Passthrough upgrade error: {}", e);
                    if capture {
                        ctx_clone.app_state.emit_request_event_owned(CapturedRequestEvent {
                            id: request_id.clone(),
                            event_type: RequestEventType::Error,
                            data: CapturedRequestData {
                                id: request_id,
                                timestamp,
                                method: "CONNECT".to_string(),
                                url: connect_url,
                                host,
                                path: "/".to_string(),
                                duration_ms: Some(start.elapsed().as_millis() as u64),
                                protocol: "tunnel".to_string(),
                                error: Some(e.to_string()),
                                remote_addr: Some(peer_addr_string),
                                ..Default::default()
                            },
                        });
                    }
                }
                (_, Err(e)) => {
                    tracing::debug!("Passthrough upstream connect error for {}:{}: {}", host, port, e);
                    if capture {
                        ctx_clone.app_state.emit_request_event_owned(CapturedRequestEvent {
                            id: request_id.clone(),
                            event_type: RequestEventType::Error,
                            data: CapturedRequestData {
                                id: request_id,
                                timestamp,
                                method: "CONNECT".to_string(),
                                url: connect_url,
                                host,
                                path: "/".to_string(),
                                duration_ms: Some(start.elapsed().as_millis() as u64),
                                protocol: "tunnel".to_string(),
                                error: Some(e.to_string()),
                                remote_addr: Some(peer_addr_string),
                                ..Default::default()
                            },
                        });
                    }
                }
            }
        });
    } else {
        // MITM tunnel: run cold host certificate generation CONCURRENTLY with
        // `hyper::upgrade::on(req)` so signing overlaps with the 200 flush.
        tokio::task::spawn(async move {
            let (upgrade_res, acceptor_res) = tokio::join!(
                hyper::upgrade::on(req),
                TlsAcceptor::get_or_create_async(
                    ca.clone(),
                    host.clone(),
                    ctx_clone.enable_http2,
                )
            );
            match (upgrade_res, acceptor_res) {
                (Ok(upgraded), Ok(acceptor)) => {
                    let io = TokioIo::new(upgraded);
                    if let Err(e) =
                        tunnel_connection(io, acceptor, &host, port, ca, ctx_clone, client_ip).await
                    {
                        tracing::debug!("Tunnel error for {}: {}", request_id, e);
                    }
                }
                (Err(e), _) => {
                    tracing::error!("Upgrade error: {}", e);
                }
                (_, Err(e)) => {
                    tracing::error!("Failed to create TLS acceptor for {}: {}", host, e);
                }
            }
        });
    }

    // Return 200 Connection Established
    Ok(build_box_response(
        Response::builder().status(200),
        Empty::<Bytes>::new()
            .map_err(|_: std::convert::Infallible| unreachable!())
            .boxed(),
    ))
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

/// Validate hostname for CONNECT requests
/// Allows localhost, IP addresses, and valid domain names
fn is_valid_hostname(host: &str) -> bool {
    // Allow localhost
    if host == "localhost" {
        return true;
    }

    // Allow IP addresses (both IPv4 and IPv6, with or without URI brackets)
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if bare.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }

    // Basic domain name validation
    // - Must not be empty
    // - Must not start or end with a dot or hyphen
    // - Labels must be 1-63 characters
    // - Total length must be <= 253 characters
    if host.is_empty() || host.len() > 253 {
        return false;
    }

    if host.starts_with('.') || host.ends_with('.') || host.starts_with('-') || host.ends_with('-')
    {
        return false;
    }

    // Check each label
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        // Allow alphanumeric and hyphens
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return false;
        }
    }

    true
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

/// Handle WebSocket upgrade request
#[allow(clippy::too_many_arguments)]
async fn handle_websocket_upgrade(
    req: Request<Incoming>,
    request_id: &str,
    timestamp: i64,
    host: &str,
    path: &str,
    port: u16,
    secure: bool,
    original_request_headers: &HeaderMap,
    request_headers: &HashMap<String, String>,
    peer_addr: SocketAddr,
    ctx: Arc<ProxyContext>,
) -> std::result::Result<Response<BoxBody<Bytes, hyper::Error>>, hyper::Error> {
    let method = req.method().to_string();
    let base_ws_url = websocket::build_ws_url(host, port, path, secure);
    let client_ip = peer_addr.ip().to_string();
    let rule_protocol = if secure { "wss" } else { "ws" };
    let matched_rules = ctx.rule_engine.match_request_with_client_ip(
        &method,
        host,
        path,
        rule_protocol,
        port,
        request_headers,
        Some(&client_ip),
    );
    let matched_rule_ids: Vec<String> = matched_rules
        .iter()
        .map(|r| r.rule.raw_line.clone())
        .collect();

    let request_modification = if !matched_rules.is_empty() {
        let _ = ctx.app_state.ensure_values_loaded().await;
        let query_map = build_query_map(&base_ws_url);
        let cookie_map = build_cookie_map(request_headers);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let values_ctx = RequestCtx {
            url: &base_ws_url,
            method: &method,
            client_ip: &client_ip,
            req_headers: request_headers,
            query: &query_map,
            req_cookies: &cookie_map,
            now_ms,
        };
        let remote_resources = ResolvedResources::new();
        let resolve_ctx = ResolveCtx {
            store: Some(&ctx.app_state.values_store),
            ctx: Some(&values_ctx),
            remote_resources: Some(&remote_resources),
        };
        apply_request_rules_with_values(
            &matched_rules,
            &base_ws_url,
            &method,
            request_headers,
            None,
            &resolve_ctx,
        )
    } else {
        crate::rules::RequestModification::default()
    };

    if !matched_rules.is_empty() && crate::rules::should_abort(&request_modification) {
        return Ok(build_box_response(
            Response::builder()
                .status(444)
                .header("connection", "close"),
            Empty::<Bytes>::new()
                .map_err(|_: std::convert::Infallible| unreachable!())
                .boxed(),
        ));
    }

    if let Some(delay_ms) = request_modification.delay_ms {
        tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
    }

    let resolved = match resolve_upstream_target(
        &base_ws_url,
        host,
        port,
        rule_protocol,
        &request_modification,
    ) {
        Ok(mut rt) => {
            if let Some(rest) = rt.url.strip_prefix("http://") {
                rt.url = format!("ws://{}", rest);
            } else if let Some(rest) = rt.url.strip_prefix("https://") {
                rt.url = format!("wss://{}", rest);
            }
            rt
        }
        Err(e) => {
            return Ok(error_response(502, ProxyErrorKind::Request, &e.to_string()));
        }
    };

    if is_self_proxy_loop(&resolved.url, ctx.listen_port.load(Ordering::Relaxed)) {
        return Ok(error_response(
            508,
            ProxyErrorKind::Request,
            "WebSocket proxy loop detected: target resolves back to PostGate listener port",
        ));
    }

    let forward_headers = if !matched_rules.is_empty() {
        build_forward_request_headers_with_host(
            original_request_headers,
            request_headers,
            &request_modification.headers,
            &request_modification.headers_to_remove,
            true,
            resolved.fallback_host_header.as_deref(),
        )
    } else {
        original_request_headers.clone()
    };
    let display_path = path_and_query_from_url(&resolved.url).unwrap_or_else(|| path.to_string());
    let display_host = url::Url::parse(&resolved.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| host.to_string());

    let capture = matched_rules.is_empty() || crate::rules::capture_enabled(&request_modification);
    let meta = websocket::WebSocketCaptureMeta {
        request_id: request_id.to_string(),
        timestamp,
        method,
        url: resolved.url.clone(),
        host: display_host,
        path: display_path,
        request_headers: headermap_to_flat(&forward_headers),
        matched_rules: matched_rule_ids,
        tls_version: None,
        remote_addr: Some(peer_addr.to_string()),
        capture,
    };

    match websocket::handle_hyper_upgrade(
        req,
        resolved.url,
        forward_headers,
        &ctx.dns_resolver,
        resolved.dns_override,
        ctx.app_state.clone(),
        meta,
    )
    .await
    {
        Ok(response) => Ok(response),
        Err(e) => Ok(error_response(
            502,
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
        Self {
            inner,
            connection_id,
            app_state,
            capture,
            complete_meta,
            parser: sse::SseParser::new(),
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
