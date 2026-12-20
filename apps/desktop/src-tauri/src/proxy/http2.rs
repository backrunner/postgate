//! HTTP/2 support for proxy connections
//!
//! This module provides HTTP/2 server-side handling for MITM'd TLS tunnels.
//!
//! It mirrors the HTTP/1.1-over-TLS path in `tunnel.rs`: rule matching, value
//! resolution, short-circuit responses, plugin `handleRequest` /
//! `handleResponse`, debug script injection and response body/header rewriting
//! all apply here too — otherwise ALPN-picked h2 silently bypasses the entire
//! PostGate feature set.

use crate::error::{PostGateError, Result};
use crate::plugin::{PluginRequest, PluginRequestContext};
use crate::proxy::body::{
    collect_body, BodyStorage, BoundedBodyAccumulator, CapturedBody, MAX_BODY_SIZE,
};
use crate::proxy::dns::DNS_HOST_OVERRIDE;
use crate::proxy::error_page::ProxyErrorKind;
use crate::proxy::forward::path_and_query_from_url;
use crate::proxy::handler::{
    is_self_proxy_loop, prefetch_response_remote_resources, resolve_upstream_target, ProxyContext,
    SseCompleteMeta,
};
use crate::proxy::headers::{
    apply_headers_to_response_builder_h2, apply_owned_headers_to_response_builder,
    build_forward_request_headers_with_host, build_forward_response_headers, headermap_to_flat,
    strip_h2_forbidden_headers_in_place, strip_hop_by_hop_request_headers,
    sync_request_body_headers,
};
use crate::proxy::passthrough::PassthroughTimingBase;
use crate::proxy::sse;
use crate::proxy::throttle::{ThrottleConfig, ThrottledSender};
use crate::proxy::upstream::{UpstreamTimingSample, UPSTREAM_TIMING};
use crate::rules::{
    apply_request_rules_with_values, apply_response_rules_with_values, feature, is_enabled,
    persist_request_writes, remote_resource_urls_for_request,
    rules_have_response_actions, rules_may_short_circuit_request, rules_may_use_values,
    rules_require_request_body, rules_require_response_body_for_response, RequestWriteContext,
    ResolveCtx, ResolvedResources,
};
use crate::state::{AppState, CapturedRequestData, CapturedRequestEvent, RequestEventType};
use crate::values::RequestCtx;
use bytes::{Bytes, BytesMut};
use h2::server::SendResponse;
use h2::RecvStream;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Body, Frame, SizeHint};
use hyper::{HeaderMap, Method, Request, Response};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::Uuid;

/// Check if a connection should use HTTP/2
pub fn should_use_http2(alpn: Option<&[u8]>) -> bool {
    alpn.map(|p| p == b"h2").unwrap_or(false)
}

/// HTTP/2 forbids a handful of hop-by-hop request / response headers
/// (RFC 7540 §8.1.2.2). Sending them upstream or back to the client yields
/// stream resets or GOAWAY frames.
fn is_h2_forbidden_header(name: &str) -> bool {
    matches!(
        name,
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" | "host" // h2 uses :authority instead
    )
}

/// `TE` may only appear with the single value `trailers` in HTTP/2.
fn sanitize_te_header(value: &str) -> Option<&str> {
    if value.eq_ignore_ascii_case("trailers") {
        Some("trailers")
    } else {
        None
    }
}

/// Handle an HTTP/2 connection from client with tuned flow-control windows
/// (1 MiB stream / 4 MiB connection / 64 KiB max frame / 256 concurrent streams)
/// to avoid 64 KiB WINDOW_UPDATE round-trip stalls on modern multiplexed traffic.
pub async fn handle_http2_connection<S>(
    stream: S,
    host: String,
    port: u16,
    ctx: Arc<ProxyContext>,
    tls_version: String,
    client_ip: String,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut builder = h2::server::Builder::new();
    builder
        .initial_window_size(1024 * 1024)
        .initial_connection_window_size(4 * 1024 * 1024)
        .max_frame_size(64 * 1024)
        .max_concurrent_streams(256);

    let mut connection = builder
        .handshake(stream)
        .await
        .map_err(|e| PostGateError::Proxy(format!("H2 handshake error: {}", e)))?;

    while let Some(result) = connection.accept().await {
        let (request, respond) =
            result.map_err(|e| PostGateError::Proxy(format!("H2 accept error: {}", e)))?;

        let host = host.clone();
        let ctx = ctx.clone();
        let tls_ver = tls_version.clone();
        let client_ip = client_ip.clone();

        tokio::spawn(async move {
            if let Err(e) =
                handle_http2_request(request, respond, &host, port, ctx, &tls_ver, &client_ip).await
            {
                tracing::error!("HTTP/2 request error: {}", e);
            }
        });
    }

    Ok(())
}

/// Handle a single HTTP/2 request through the full PostGate pipeline.
async fn handle_http2_request(
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    host: &str,
    port: u16,
    ctx: Arc<ProxyContext>,
    tls_version: &str,
    client_ip: &str,
) -> Result<()> {
    let request_id = Uuid::new_v4().to_string();
    let start_time = std::time::Instant::now();
    let timestamp = chrono::Utc::now().timestamp_millis();

    let method = request.method().clone();
    let method_str = method.to_string();
    let path = request
        .uri()
        .path_and_query()
        .map(|pq| pq.to_string())
        .unwrap_or_else(|| "/".to_string());

    // Build URL — omit default port 443 for cleaner display (matches tunnel.rs).
    let url = if port == 443 {
        format!("https://{}{}", host, path)
    } else {
        format!("https://{}:{}{}", host, port, path)
    };

    let request_headers: HashMap<String, String> = headermap_to_flat(request.headers());
    let content_type = request_headers.get("content-type").cloned();

    // Match rules
    let rule_match_start = std::time::Instant::now();
    let matched_rules = ctx.rule_engine.match_request_with_client_ip(
        &method_str,
        host,
        &path,
        "https",
        port,
        &request_headers,
        Some(client_ip),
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

    // Buffer request body ONLY when a matched rule requires request bytes or
    // may short-circuit; otherwise stream the H2 RecvStream straight upstream
    // while capturing a bounded prefix (matching HTTP/1 & HTTPS streaming).
    let (parts, body) = request.into_parts();
    let buffer_request_body = has_matched_rules
        && (rules_require_request_body(&matched_rules)
            || rules_may_short_circuit_request(&matched_rules));
    let (request_body, streaming_body) = if buffer_request_body {
        (Some(collect_h2_body(body).await?), None)
    } else {
        (None, Some(body))
    };

    let request_size = Arc::new(AtomicU64::new(
        request_body
            .as_ref()
            .map(|body| body.size as u64)
            .unwrap_or(0),
    ));

    // Zero-rule + lazy-values fast path
    let (query_map, cookie_map, now_ms, mut remote_resources, mut request_modification) =
        if has_matched_rules {
            let uses_values = rules_may_use_values(&matched_rules);
            let (query_map, cookie_map, now_ms) = if uses_values {
                let _ = ctx.app_state.ensure_values_loaded().await;
                (
                    super::handler::tunnel_value_helpers::query_map(&url),
                    super::handler::tunnel_value_helpers::cookie_map(&request_headers),
                    chrono::Utc::now().timestamp_millis(),
                )
            } else {
                (HashMap::new(), HashMap::new(), timestamp)
            };
            let values_ctx = RequestCtx {
                url: &url,
                method: &method_str,
                client_ip,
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
                &url,
                &method_str,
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
        url: &url,
        method: &method_str,
        client_ip,
        req_headers: &request_headers,
        query: &query_map,
        req_cookies: &cookie_map,
        now_ms,
    };

    // `enable://abort` — tear down the h2 stream. Returning from the handler
    // closes the stream without sending a response.
    if has_matched_rules && crate::rules::should_abort(&request_modification) {
        tracing::debug!("abort:// matched for {}; closing h2 stream", url);
        respond.send_reset(h2::Reason::CANCEL);
        return Ok(());
    }

    let capture = !has_matched_rules || crate::rules::capture_enabled(&request_modification);
    let force_res_write =
        has_matched_rules && is_enabled(&request_modification, feature::FORCE_RES_WRITE);

    let final_method = request_modification
        .method
        .as_deref()
        .and_then(|m| Method::from_bytes(m.as_bytes()).ok())
        .unwrap_or_else(|| method.clone());
    let final_method_str = if request_modification.method.is_some() {
        final_method.to_string()
    } else {
        method_str.clone()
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

    let url_modified = request_modification.target_host.is_some()
        || request_modification.path.is_some()
        || request_modification.query_params.is_some();
    let resolved_target = resolve_upstream_target(&url, host, port, "https", &request_modification);
    let (absolute_url, dns_override, fallback_host_header) = match resolved_target {
        Ok(rt) => (Ok(rt.url), rt.dns_override, rt.fallback_host_header),
        Err(e) => (Err(e), None, None),
    };
    let display_url = absolute_url.as_ref().cloned().unwrap_or_else(|e| {
        tracing::error!("Failed to apply h2 URL modifications for {}: {}", url, e);
        url.clone()
    });
    let display_path = if url_modified {
        path_and_query_from_url(&display_url).unwrap_or_else(|| path.clone())
    } else {
        path.clone()
    };
    let target_is_plain_http = display_url.starts_with("http://");

    // Build the upstream HeaderMap: zero-rule path strips hop-by-hop in place.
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
                url: &display_url,
                headers: &forward_headers,
                body: &body_to_send,
                force: is_enabled(&request_modification, feature::FORCE_REQ_WRITE),
            },
        );
    }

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
                url: display_url.clone(),
                host: host.to_string(),
                path: display_path.clone(),
                request_headers: Some(request_headers.clone()),
                protocol: "h2".to_string(),
                content_type: content_type.clone(),
                matched_rules: matched_rule_ids.clone(),
                tls_version: Some(tls_version.to_string()),
                remote_addr: Some(client_ip.to_string()),
                ..Default::default()
            },
        });
    }

    // Handle short-circuit responses (redirect / file / statusCode / ...)
    if let Some(short_circuit) = request_modification.short_circuit {
        let response_headers = short_circuit.headers;
        let response_content_type = response_headers.get("content-type").cloned();
        prefetch_response_remote_resources(
            &ctx,
            &mut remote_resources,
            &matched_rules,
            &display_url,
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
                url: &display_url,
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

            ctx.app_state.emit_request_event(&CapturedRequestEvent {
                id: request_id.clone(),
                event_type: RequestEventType::Completed,
                data: CapturedRequestData {
                    id: request_id.clone(),
                    timestamp,
                    method: final_method_str.clone(),
                    url: display_url.clone(),
                    host: host.to_string(),
                    path: display_path.clone(),
                    request_headers: Some(request_headers.clone()),
                    response_status: Some(final_response.status),
                    response_headers: Some(final_response.flat_headers.clone()),
                    duration_ms: Some(duration),
                    matched_rules: matched_rule_ids.clone(),
                    protocol: "h2".to_string(),
                    content_type: final_response.flat_headers.get("content-type").cloned(),
                    request_size: request_size.load(Ordering::Relaxed),
                    response_size: Some(final_response.body.len() as u64),
                    tls_version: Some(tls_version.to_string()),
                    remote_addr: Some(client_ip.to_string()),
                    ..Default::default()
                },
            });
        }

        send_h2_response_headermap(
            &mut respond,
            final_response.status,
            &final_response.headers,
            final_response.body,
            None,
        )
        .await?;
        return Ok(());
    }

    // Apply plugin handleRequest if a plugin was matched
    if let Some(ref plugin_info) = request_modification.plugin {
        let plugin_request = PluginRequest {
            id: request_id.clone(),
            method: final_method_str.clone(),
            url: display_url.clone(),
            host: host.to_string(),
            path: display_path.clone(),
            query: extract_query_params(&display_url),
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
            matched_pattern: display_url.clone(),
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
                    &display_url,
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
                        url: &display_url,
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

                if capture {
                    let response_body = CapturedBody {
                        data: final_response.body.clone(),
                        size: final_response.body.len(),
                        truncated: false,
                    };
                    ctx.body_storage
                        .store_response_body(&request_id, response_body.clone())
                        .await;
                    ctx.app_state.persist_body(
                        request_id.clone(),
                        response_body.capture_bytes(),
                        false,
                    );

                    ctx.app_state.emit_request_event(&CapturedRequestEvent {
                        id: request_id.clone(),
                        event_type: RequestEventType::Completed,
                        data: CapturedRequestData {
                            id: request_id.clone(),
                            timestamp,
                            method: final_method_str.clone(),
                            url: display_url.clone(),
                            host: host.to_string(),
                            path: display_path.clone(),
                            request_headers: Some(request_headers.clone()),
                            response_status: Some(final_response.status),
                            response_headers: Some(final_response.flat_headers.clone()),
                            duration_ms: Some(duration),
                            matched_rules: matched_rule_ids.clone(),
                            protocol: "h2".to_string(),
                            content_type: final_response.flat_headers.get("content-type").cloned(),
                            request_size: request_size.load(Ordering::Relaxed),
                            response_size: Some(final_response.body.len() as u64),
                            tls_version: Some(tls_version.to_string()),
                            remote_addr: Some(client_ip.to_string()),
                            ..Default::default()
                        },
                    });
                }

                send_h2_response_headermap(
                    &mut respond,
                    final_response.status,
                    &final_response.headers,
                    final_response.body,
                    None,
                )
                .await?;
                return Ok(());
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

    if let Ok(ref target_url) = absolute_url {
        if is_self_proxy_loop(target_url, ctx.listen_port.load(Ordering::Relaxed)) {
            let loop_msg = format!(
                "Proxy loop detected: target '{}' resolves back to PostGate listener port",
                target_url
            );
            if capture {
                ctx.app_state.emit_request_event_owned(CapturedRequestEvent {
                    id: request_id.clone(),
                    event_type: RequestEventType::Error,
                    data: CapturedRequestData {
                        id: request_id,
                        timestamp,
                        method: final_method_str,
                        url: display_url,
                        host: host.to_string(),
                        path: display_path,
                        request_headers: Some(request_headers),
                        duration_ms: Some(start_time.elapsed().as_millis() as u64),
                        matched_rules: matched_rule_ids,
                        protocol: "h2".to_string(),
                        request_size: request_size.load(Ordering::Relaxed),
                        error: Some(loop_msg.clone()),
                        tls_version: Some(tls_version.to_string()),
                        remote_addr: Some(client_ip.to_string()),
                        ..Default::default()
                    },
                });
            }
            let _ =
                send_h2_error_response(&mut respond, 508, ProxyErrorKind::Request, &loop_msg).await;
            return Ok(());
        }
    }

    // Apply request delay if specified
    if let Some(delay_ms) = request_modification.delay_ms {
        tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
    }

    let upstream_body: super::upstream::UpstreamBody = match streaming_body {
        Some(body) if body.is_end_stream() => Empty::<Bytes>::new()
            .map_err(|_: std::convert::Infallible| unreachable!())
            .boxed(),
        Some(body) => H2RequestCapturingBody::new(
            body,
            request_id.clone(),
            ctx.app_state.clone(),
            ctx.body_storage.clone(),
            request_size.clone(),
            capture,
        )
        .boxed(),
        None => Full::new(body_to_send.clone())
            .map_err(|_| unreachable!())
            .boxed(),
    };

    // Always issue a streaming upstream request first, then inspect actual
    // response `(status, headers, Content-Type)` before deciding whether to
    // buffer the response body!
    let forward_start = std::time::Instant::now();
    let upstream_timing = UpstreamTimingSample::new();
    let dispatch_fut = async {
        match absolute_url {
            Ok(target_url) => {
                if let Some(proxy) = request_modification.upstream_proxy.as_ref() {
                    super::upstream::forward_stream_via_proxy(
                        &ctx.upstream_client,
                        final_method.clone(),
                        &target_url,
                        &forward_header_map,
                        upstream_body,
                        proxy,
                        request_modification.timeout_ms,
                    )
                    .await
                } else {
                    super::upstream::forward_stream_owned_headermap_body(
                        &ctx.upstream_client,
                        final_method.clone(),
                        &target_url,
                        forward_header_map,
                        upstream_body,
                        request_modification.timeout_ms,
                    )
                    .await
                }
            }
            Err(e) => Err(e),
        }
    };
    let stream_result = if let Some(ov) = dns_override {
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

    let (up_parts, up_body) = match stream_result {
        Ok(pair) => pair,
        Err(e) => {
            let duration = start_time.elapsed().as_millis() as u64;
            tracing::error!("HTTP/2 forward error: {}", e);
            if capture {
                ctx.app_state.emit_request_event_owned(CapturedRequestEvent {
                    id: request_id.clone(),
                    event_type: RequestEventType::Error,
                    data: CapturedRequestData {
                        id: request_id,
                        timestamp,
                        method: final_method_str,
                        url: display_url,
                        host: host.to_string(),
                        path: display_path,
                        request_headers: Some(request_headers),
                        duration_ms: Some(duration),
                        matched_rules: matched_rule_ids,
                        protocol: "h2".to_string(),
                        request_size: request_size.load(Ordering::Relaxed),
                        error: Some(e.to_string()),
                        tls_version: Some(tls_version.to_string()),
                        remote_addr: Some(client_ip.to_string()),
                        ..Default::default()
                    },
                });
            }
            let _ = send_h2_error_response(
                &mut respond,
                502,
                ProxyErrorKind::Upstream,
                &e.to_string(),
            )
            .await;
            return Ok(());
        }
    };

    let status = up_parts.status.as_u16();
    let raw_response_ct = up_parts
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let has_response_rules = has_matched_rules && rules_have_response_actions(&matched_rules);

    // 1. Live SSE streaming over HTTP/2
    if sse::is_sse_response(raw_response_ct.as_deref()) {
        let original_resp_headers = up_parts.headers;
        let (final_status, mut final_header_map) = if has_response_rules {
            let upstream_flat = headermap_to_flat(&original_resp_headers);
            let resolve_ctx = ResolveCtx {
                store: Some(&ctx.app_state.values_store),
                ctx: Some(&values_ctx),
                remote_resources: Some(&remote_resources),
            };
            let response_modification = apply_response_rules_with_values(
                &matched_rules,
                &display_url,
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
        strip_h2_forbidden_headers_in_place(&mut final_header_map);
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
                    url: display_url.clone(),
                    host: host.to_string(),
                    path: display_path.clone(),
                    request_headers: Some(request_headers.clone()),
                    response_status: Some(final_status),
                    response_headers: Some(response_headers.clone()),
                    matched_rules: matched_rule_ids.clone(),
                    protocol: "sse".to_string(),
                    content_type: raw_response_ct.clone(),
                    request_size: request_size.load(Ordering::Relaxed),
                    tls_version: Some(tls_version.to_string()),
                    remote_addr: Some(client_ip.to_string()),
                    ..Default::default()
                },
            });
        }
        let builder = Response::builder().status(final_status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        let h2_response = builder
            .body(())
            .map_err(|e| PostGateError::Proxy(format!("Failed to build h2 SSE response: {e}")))?;
        let already_end_stream = up_body.is_end_stream();
        let mut send_stream = respond
            .send_response(h2_response, already_end_stream)
            .map_err(|e| PostGateError::Proxy(format!("Failed to send h2 SSE headers: {e}")))?;
        let sse_meta = SseCompleteMeta {
            timestamp,
            method: final_method_str,
            url: display_url,
            host: host.to_string(),
            path: display_path,
            request_headers,
            response_status: final_status,
            response_headers,
            matched_rules: matched_rule_ids,
            content_type: raw_response_ct,
            request_size,
            tls_version: Some(tls_version.to_string()),
            remote_addr: Some(client_ip.to_string()),
            request_start: start_time,
        };
        pump_sse_into_h2(
            up_body,
            &mut send_stream,
            already_end_stream,
            request_id,
            sse_meta,
            ctx.app_state.clone(),
            capture,
        )
        .await?;
        return Ok(());
    }

    // 2. Fast streaming path when no matched rule has response-stage actions
    if !has_response_rules {
        let mut final_header_map = up_parts.headers;
        strip_h2_forbidden_headers_in_place(&mut final_header_map);
        let final_headers = if capture {
            headermap_to_flat(&final_header_map)
        } else {
            HashMap::new()
        };
        let builder = Response::builder().status(status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        let h2_response = builder
            .body(())
            .map_err(|e| PostGateError::Proxy(format!("Failed to build response: {}", e)))?;
        let already_end_stream = up_body.is_end_stream();
        let mut send_stream = respond
            .send_response(h2_response, already_end_stream)
            .map_err(|e| PostGateError::Proxy(format!("Failed to send h2 headers: {}", e)))?;

        let pump_meta = super::passthrough::PassthroughMeta {
            request_id,
            timestamp,
            method: final_method_str,
            url: display_url,
            host: host.to_string(),
            path: display_path,
            request_headers,
            response_status: status,
            response_headers: final_headers,
            matched_rules: matched_rule_ids,
            protocol: "h2".to_string(),
            content_type: raw_response_ct,
            request_size: request_size.clone(),
            start_time,
            timing_base: Some(timing_base),
            persistence_enabled: ctx.app_state.is_persistence_enabled(),
            tls_version: Some(tls_version.to_string()),
            remote_addr: Some(client_ip.to_string()),
            capture,
        };
        pump_incoming_into_h2(
            up_body,
            &mut send_stream,
            already_end_stream,
            pump_meta,
            ctx.app_state.clone(),
            ctx.body_storage.clone(),
        )
        .await?;
        return Ok(());
    }

    // 3. Deferred response-body decision
    let original_resp_headers = up_parts.headers;
    let upstream_headers: HashMap<String, String> = headermap_to_flat(&original_resp_headers);
    let need_buffer = rules_require_response_body_for_response(
        &matched_rules,
        &display_url,
        &final_method_str,
        &request_headers,
        &upstream_headers,
        status,
        raw_response_ct.as_deref(),
    );

    if !need_buffer {
        prefetch_response_remote_resources(
            &ctx,
            &mut remote_resources,
            &matched_rules,
            &display_url,
            &final_method_str,
            &request_headers,
            &upstream_headers,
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
            &display_url,
            &final_method_str,
            &request_headers,
            &upstream_headers,
            status,
            None,
            raw_response_ct.as_deref(),
            &resolve_ctx,
        );
        let final_status = response_modification.status_code.unwrap_or(status);
        let mut final_header_map: HeaderMap = build_forward_response_headers(
            &original_resp_headers,
            &upstream_headers,
            &response_modification,
            None,
        );
        let final_headers = if capture {
            headermap_to_flat(&final_header_map)
        } else {
            HashMap::new()
        };
        strip_h2_forbidden_headers_in_place(&mut final_header_map);

        if let Some(delay_ms) = response_modification.delay_ms {
            tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
        }

        let builder = Response::builder().status(final_status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        let h2_response = builder
            .body(())
            .map_err(|e| PostGateError::Proxy(format!("Failed to build response: {}", e)))?;
        let already_end_stream = up_body.is_end_stream();
        let mut send_stream = respond
            .send_response(h2_response, already_end_stream)
            .map_err(|e| PostGateError::Proxy(format!("Failed to send h2 headers: {}", e)))?;

        let pump_meta = super::passthrough::PassthroughMeta {
            request_id,
            timestamp,
            method: final_method_str,
            url: display_url,
            host: host.to_string(),
            path: display_path,
            request_headers,
            response_status: final_status,
            response_headers: final_headers,
            matched_rules: matched_rule_ids,
            protocol: "h2".to_string(),
            content_type: raw_response_ct,
            request_size: request_size.clone(),
            start_time,
            timing_base: Some(timing_base),
            persistence_enabled: ctx.app_state.is_persistence_enabled(),
            tls_version: Some(tls_version.to_string()),
            remote_addr: Some(client_ip.to_string()),
            capture,
        };
        pump_incoming_into_h2(
            up_body,
            &mut send_stream,
            already_end_stream,
            pump_meta,
            ctx.app_state.clone(),
            ctx.body_storage.clone(),
        )
        .await?;
        return Ok(());
    }

    // 4. Buffering path (rules actually rewrite this response's body)
    let response_body = match collect_body(up_body, MAX_BODY_SIZE).await {
        Ok(b) => b,
        Err(e) => {
            let duration = start_time.elapsed().as_millis() as u64;
            tracing::error!("HTTP/2 response body error: {}", e);
            if capture {
                ctx.app_state.emit_request_event_owned(CapturedRequestEvent {
                    id: request_id.clone(),
                    event_type: RequestEventType::Error,
                    data: CapturedRequestData {
                        id: request_id,
                        timestamp,
                        method: final_method_str,
                        url: display_url,
                        host: host.to_string(),
                        path: display_path,
                        request_headers: Some(request_headers),
                        duration_ms: Some(duration),
                        matched_rules: matched_rule_ids,
                        protocol: "h2".to_string(),
                        request_size: request_size.load(Ordering::Relaxed),
                        error: Some(e.to_string()),
                        tls_version: Some(tls_version.to_string()),
                        remote_addr: Some(client_ip.to_string()),
                        ..Default::default()
                    },
                });
            }
            let _ = send_h2_error_response(
                &mut respond,
                502,
                ProxyErrorKind::Upstream,
                &e.to_string(),
            )
            .await;
            return Ok(());
        }
    };
    let response_content_type = raw_response_ct;

    prefetch_response_remote_resources(
        &ctx,
        &mut remote_resources,
        &matched_rules,
        &display_url,
        &final_method_str,
        &request_headers,
        &upstream_headers,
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
            url: &display_url,
            host,
            path: &display_path,
            method: &final_method_str,
            request_headers: &request_headers,
            request_body: &body_to_send,
            upstream_status: status,
            original_resp_headers: &original_resp_headers,
            upstream_headers: &upstream_headers,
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
                url: display_url,
                host: host.to_string(),
                path: display_path,
                request_headers: Some(request_headers),
                response_status: Some(finalized.status),
                response_headers: Some(finalized.flat_headers.clone()),
                duration_ms: Some(final_duration),
                matched_rules: matched_rule_ids,
                protocol: "h2".to_string(),
                content_type: finalized.flat_headers.get("content-type").cloned(),
                request_size: request_size.load(Ordering::Relaxed),
                response_size: Some(final_size),
                tls_version: Some(tls_version.to_string()),
                remote_addr: Some(client_ip.to_string()),
                timing: Some(timing),
                ..Default::default()
            },
        });
    }

    send_h2_response_headermap(
        &mut respond,
        finalized.status,
        &finalized.headers,
        finalized.body,
        finalized.speed_kbps,
    )
    .await?;
    Ok(())
}

/// Write a `Bytes` chunk to an HTTP/2 `SendStream` while honoring client
/// flow-control windows via `poll_capacity`, preventing unbounded send-buffer
/// growth on slow clients / large downloads.
async fn write_h2_chunk(
    send_stream: &mut h2::SendStream<Bytes>,
    mut chunk: Bytes,
    end_stream: bool,
) -> Result<()> {
    if chunk.is_empty() {
        if end_stream {
            send_stream
                .send_data(Bytes::new(), true)
                .map_err(|e| PostGateError::Proxy(format!("h2 end-of-stream error: {}", e)))?;
        }
        return Ok(());
    }

    while !chunk.is_empty() {
        send_stream.reserve_capacity(chunk.len());
        let cap = std::future::poll_fn(|cx| send_stream.poll_capacity(cx))
            .await
            .ok_or_else(|| PostGateError::Proxy("h2 stream closed while awaiting capacity".into()))?
            .map_err(|e| PostGateError::Proxy(format!("h2 flow-control error: {}", e)))?;
        if cap == 0 {
            continue;
        }
        let to_send = chunk.split_to(cap.min(chunk.len()));
        let is_last = end_stream && chunk.is_empty();
        send_stream
            .send_data(to_send, is_last)
            .map_err(|e| PostGateError::Proxy(format!("h2 send_data error: {}", e)))?;
    }

    Ok(())
}

/// Write an HTTP/2 response from a flat header map, filtering out
/// hop-by-hop headers that HTTP/2 forbids and sanitizing `TE`.
async fn send_h2_response(
    respond: &mut SendResponse<Bytes>,
    status: u16,
    headers: &HashMap<String, String>,
    body: Bytes,
) -> Result<()> {
    let mut builder = Response::builder().status(status);
    {
        let header_map = builder
            .headers_mut()
            .ok_or_else(|| PostGateError::Proxy("Invalid response builder state".into()))?;
        apply_flat_headers_to(header_map, headers);
    }

    let response = builder
        .body(())
        .map_err(|e| PostGateError::Proxy(format!("Failed to build h2 response: {}", e)))?;

    let end_stream = body.is_empty();
    let mut send_stream = respond
        .send_response(response, end_stream)
        .map_err(|e| PostGateError::Proxy(format!("Failed to send h2 response headers: {}", e)))?;

    if !end_stream {
        write_h2_chunk(&mut send_stream, body, true).await?;
    }
    Ok(())
}

async fn send_h2_error_response(
    respond: &mut SendResponse<Bytes>,
    status: u16,
    kind: ProxyErrorKind,
    message: &str,
) -> Result<()> {
    let body = crate::proxy::error_page::html_error_body(status, kind, message);
    let headers = crate::proxy::error_page::html_error_headers(body.len());
    send_h2_response(respond, status, &headers, body).await
}

/// Same as [`send_h2_response`] but takes a fully-built `HeaderMap` so
/// multi-value headers (e.g. multiple `Set-Cookie` lines) are emitted as
/// distinct h2 header entries instead of being collapsed through a flat
/// map. Used by the multi-value-preserving buffering path.
async fn send_h2_response_headermap(
    respond: &mut SendResponse<Bytes>,
    status: u16,
    headers: &HeaderMap,
    body: Bytes,
    speed_kbps: Option<u64>,
) -> Result<()> {
    let builder = Response::builder().status(status);
    let builder = apply_headers_to_response_builder_h2(builder, headers);

    let response = builder
        .body(())
        .map_err(|e| PostGateError::Proxy(format!("Failed to build h2 response: {}", e)))?;

    let end_stream = body.is_empty();
    let mut send_stream = respond
        .send_response(response, end_stream)
        .map_err(|e| PostGateError::Proxy(format!("Failed to send h2 response headers: {}", e)))?;

    if !end_stream {
        if let Some(kbps) = speed_kbps {
            let mut sender = ThrottledSender::new(body, ThrottleConfig::from_kbps(kbps));
            while let Some(chunk) = sender.next_chunk().await {
                let is_last = sender.is_end();
                write_h2_chunk(&mut send_stream, chunk, is_last).await?;
            }
        } else {
            write_h2_chunk(&mut send_stream, body, true).await?;
        }
    }
    Ok(())
}

/// Copy a flat `HashMap<String, String>` into a hyper `HeaderMap`, skipping
/// headers that HTTP/2 forbids.
fn apply_flat_headers_to(target: &mut HeaderMap, headers: &HashMap<String, String>) {
    for (key, value) in headers {
        let key_lower = key.to_lowercase();
        if is_h2_forbidden_header(&key_lower) {
            continue;
        }
        let value_to_use = if key_lower == "te" {
            match sanitize_te_header(value) {
                Some(v) => v.to_string(),
                None => continue,
            }
        } else {
            value.clone()
        };
        if let (Ok(name), Ok(value)) = (
            hyper::header::HeaderName::from_bytes(key_lower.as_bytes()),
            hyper::header::HeaderValue::from_str(&value_to_use),
        ) {
            target.append(name, value);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum H2CapturePhase {
    Data,
    Trailers,
    Done,
}

/// Streams an unmodified HTTP/2 request body (including trailers) directly
/// upstream while releasing H2 flow-control capacity per chunk and retaining a
/// bounded capture prefix.
struct H2RequestCapturingBody {
    inner: RecvStream,
    request_id: String,
    app_state: Arc<AppState>,
    body_storage: Arc<BodyStorage>,
    accum: BoundedBodyAccumulator,
    transferred: Arc<AtomicU64>,
    capture: bool,
    phase: H2CapturePhase,
    ended: bool,
}

impl H2RequestCapturingBody {
    fn new(
        inner: RecvStream,
        request_id: String,
        app_state: Arc<AppState>,
        body_storage: Arc<BodyStorage>,
        transferred: Arc<AtomicU64>,
        capture: bool,
    ) -> Self {
        let phase = if inner.is_end_stream() {
            H2CapturePhase::Done
        } else {
            H2CapturePhase::Data
        };
        Self {
            inner,
            request_id,
            app_state,
            body_storage,
            accum: BoundedBodyAccumulator::new(MAX_BODY_SIZE, 0),
            transferred,
            capture,
            phase,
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
            return;
        }
        let collected = self.accum.take_bytes();
        let stored = CapturedBody {
            data: collected.clone(),
            size: transferred,
            truncated: transferred > collected.len() || self.accum.is_truncated(),
        };
        self.body_storage
            .store_request_body_sync(&self.request_id, stored);
        self.app_state
            .persist_body(self.request_id.clone(), collected, true);
    }
}

impl Body for H2RequestCapturingBody {
    type Data = Bytes;
    type Error = super::upstream::UpstreamBoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Self::Data>, Self::Error>>> {
        loop {
            match self.phase {
                H2CapturePhase::Data => match self.inner.poll_data(cx) {
                    Poll::Ready(Some(Ok(chunk))) => {
                        let len = chunk.len();
                        let _ = self.inner.flow_control().release_capacity(len);
                        self.transferred.fetch_add(len as u64, Ordering::Relaxed);
                        if self.capture {
                            self.accum.push_bytes(&chunk);
                        }
                        if self.inner.is_end_stream() {
                            self.phase = H2CapturePhase::Done;
                            self.finish();
                        }
                        return Poll::Ready(Some(Ok(Frame::data(chunk))));
                    }
                    Poll::Ready(Some(Err(err))) => {
                        self.phase = H2CapturePhase::Done;
                        self.finish();
                        return Poll::Ready(Some(Err(Box::new(err))));
                    }
                    Poll::Ready(None) => {
                        if self.inner.is_end_stream() {
                            self.phase = H2CapturePhase::Done;
                            self.finish();
                            return Poll::Ready(None);
                        }
                        self.phase = H2CapturePhase::Trailers;
                    }
                    Poll::Pending => return Poll::Pending,
                },
                H2CapturePhase::Trailers => match self.inner.poll_trailers(cx) {
                    Poll::Ready(Ok(Some(trailers))) => {
                        self.phase = H2CapturePhase::Done;
                        self.finish();
                        return Poll::Ready(Some(Ok(Frame::trailers(trailers))));
                    }
                    Poll::Ready(Ok(None)) => {
                        self.phase = H2CapturePhase::Done;
                        self.finish();
                        return Poll::Ready(None);
                    }
                    Poll::Ready(Err(err)) => {
                        self.phase = H2CapturePhase::Done;
                        self.finish();
                        return Poll::Ready(Some(Err(Box::new(err))));
                    }
                    Poll::Pending => return Poll::Pending,
                },
                H2CapturePhase::Done => {
                    self.finish();
                    return Poll::Ready(None);
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.phase == H2CapturePhase::Done || self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}

impl Drop for H2RequestCapturingBody {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Collect body from H2 RecvStream, releasing flow control even on overflow
/// to prevent the upstream stalling on WINDOW_UPDATE. Uses single-chunk
/// zero-copy when the body arrives in one DATA frame.
async fn collect_h2_body(mut body: RecvStream) -> Result<CapturedBody> {
    let mut single: Option<Bytes> = None;
    let mut multi: Option<BytesMut> = None;
    let mut truncated = false;
    let mut total_size = 0usize;

    while let Some(chunk) = body.data().await {
        let chunk = chunk.map_err(|e| PostGateError::Proxy(format!("H2 body error: {}", e)))?;
        let chunk_len = chunk.len();
        let _ = body.flow_control().release_capacity(chunk_len);
        if chunk_len == 0 {
            continue;
        }
        total_size += chunk_len;
        if total_size > MAX_BODY_SIZE {
            truncated = true;
        }
        if let Some(buf) = multi.as_mut() {
            buf.extend_from_slice(&chunk);
        } else if let Some(first) = single.take() {
            let mut buf = BytesMut::with_capacity(first.len() + chunk_len);
            buf.extend_from_slice(&first);
            buf.extend_from_slice(&chunk);
            multi = Some(buf);
        } else {
            single = Some(chunk);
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

/// Pump an `Incoming` body from the upstream client into an h2 `SendStream`
/// while honoring client flow-control backpressure, forwarding trailers,
/// aborting promptly on client `RST_STREAM`, and capturing bounded bytes for UI.
async fn pump_incoming_into_h2(
    mut body: hyper::body::Incoming,
    send_stream: &mut h2::SendStream<Bytes>,
    already_ended: bool,
    meta: super::passthrough::PassthroughMeta,
    app_state: Arc<crate::state::AppState>,
    body_storage: Arc<crate::proxy::BodyStorage>,
) -> Result<()> {
    let hint = body.size_hint().lower().min(MAX_BODY_SIZE as u64) as usize;
    let mut accum = BoundedBodyAccumulator::new(MAX_BODY_SIZE, hint);
    let mut total_bytes: u64 = 0;

    if !already_ended {
        let mut sent_eos = false;
        loop {
            let next_frame = tokio::select! {
                biased;
                reason = std::future::poll_fn(|cx| send_stream.poll_reset(cx)) => {
                    tracing::debug!("h2 client cancelled stream {}: {:?}", meta.request_id, reason);
                    return Ok(());
                }
                frame = body.frame() => frame,
            };

            let Some(frame) = next_frame else {
                break;
            };
            let frame = match frame {
                Ok(f) => f,
                Err(e) => {
                    let err_msg = format!("Upstream body error: {}", e);
                    if meta.capture {
                        app_state.emit_request_event_owned(CapturedRequestEvent {
                            id: meta.request_id.clone(),
                            event_type: RequestEventType::Error,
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
                                duration_ms: Some(meta.start_time.elapsed().as_millis() as u64),
                                matched_rules: meta.matched_rules,
                                protocol: meta.protocol,
                                content_type: meta.content_type,
                                request_size: meta.request_size.load(Ordering::Relaxed),
                                response_size: Some(total_bytes),
                                error: Some(err_msg.clone()),
                                tls_version: meta.tls_version,
                                remote_addr: meta.remote_addr,
                                ..Default::default()
                            },
                        });
                    }
                    return Err(PostGateError::Proxy(err_msg));
                }
            };

            match frame.into_data() {
                Ok(chunk) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    total_bytes += chunk.len() as u64;

                    // Capture for the UI up to MAX_BODY_SIZE (zero-copy for single chunk).
                    if meta.capture {
                        accum.push_bytes(&chunk);
                    }

                    // Honor HTTP/2 flow-control windows so slow clients don't cause
                    // unbounded memory buffering inside h2::SendStream.
                    let is_eos = body.is_end_stream();
                    write_h2_chunk(send_stream, chunk, is_eos).await?;
                    if is_eos {
                        sent_eos = true;
                        break;
                    }
                }
                Err(frame) => {
                    if let Ok(mut trailers) = frame.into_trailers() {
                        strip_h2_forbidden_headers_in_place(&mut trailers);
                        send_stream
                            .send_trailers(trailers)
                            .map_err(|e| PostGateError::Proxy(format!("h2 trailers error: {}", e)))?;
                        sent_eos = true;
                        break;
                    }
                }
            }
        }

        if !sent_eos {
            // Signal end of stream with an empty trailing DATA frame.
            send_stream
                .send_data(Bytes::new(), true)
                .map_err(|e| PostGateError::Proxy(format!("h2 end-of-stream error: {}", e)))?;
        }
    }

    let duration = meta.start_time.elapsed().as_millis() as u64;
    let timing = meta
        .timing_base
        .as_ref()
        .map(|tb| tb.build_timing(meta.start_time));

    // Honor `disable://capture`: suppress storage, persistence, and emit while
    // still letting the body flow through to the client.
    if !meta.capture {
        return Ok(());
    }

    let collected = accum.take_bytes();
    let truncated = accum.is_truncated() || total_bytes as usize > collected.len();
    let final_request_size = meta.request_size.load(Ordering::Relaxed);
    let persist_body = if total_bytes > 0 {
        let stored = CapturedBody {
            data: collected.clone(),
            size: total_bytes as usize,
            truncated,
        };
        body_storage.store_response_body_sync(&meta.request_id, stored);
        meta.persistence_enabled.then_some(collected)
    } else {
        None
    };
    let req_id_for_body = persist_body.as_ref().map(|_| meta.request_id.clone());

    app_state.emit_request_event_owned(CapturedRequestEvent {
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
            response_status: Some(meta.response_status),
            response_headers: Some(meta.response_headers),
            duration_ms: Some(duration),
            matched_rules: meta.matched_rules,
            protocol: meta.protocol,
            content_type: meta.content_type,
            request_size: final_request_size,
            response_size: Some(total_bytes),
            tls_version: meta.tls_version,
            remote_addr: meta.remote_addr,
            timing,
            ..Default::default()
        },
    });

    if let (Some(req_id), Some(body_bytes)) = (req_id_for_body, persist_body) {
        app_state.persist_body(req_id, body_bytes, false);
    }

    Ok(())
}

/// Pump an upstream SSE `Incoming` stream into an HTTP/2 `SendStream` while
/// parsing and emitting live SSE events (bringing HTTPS/2 SSE to parity with HTTP/1).
async fn pump_sse_into_h2(
    mut body: hyper::body::Incoming,
    send_stream: &mut h2::SendStream<Bytes>,
    already_ended: bool,
    connection_id: String,
    meta: SseCompleteMeta,
    app_state: Arc<crate::state::AppState>,
    capture: bool,
) -> Result<()> {
    let start_time = std::time::Instant::now();
    let mut parser = sse::SseParser::new();
    let mut message_count = 0u64;
    let mut total_bytes = 0u64;
    let mut stream_error: Option<String> = None;

    if !already_ended {
        let mut sent_eos = false;
        loop {
            let next_frame = tokio::select! {
                biased;
                _ = std::future::poll_fn(|cx| send_stream.poll_reset(cx)) => {
                    break;
                }
                frame = body.frame() => frame,
            };
            let Some(frame) = next_frame else {
                break;
            };
            let frame = match frame {
                Ok(f) => f,
                Err(e) => {
                    stream_error = Some(format!("Upstream SSE error: {}", e));
                    break;
                }
            };
            if let Ok(chunk) = frame.into_data() {
                if chunk.is_empty() {
                    continue;
                }
                total_bytes += chunk.len() as u64;
                // Forward to h2 client BEFORE parsing/emitting SSE events.
                let is_eos = body.is_end_stream();
                let capture_chunk = capture.then(|| chunk.clone());
                if let Err(e) = write_h2_chunk(send_stream, chunk, is_eos).await {
                    stream_error = Some(e.to_string());
                    break;
                }
                if let Some(bytes) = capture_chunk {
                    for event in parser.feed(&bytes) {
                        message_count += 1;
                        let event_len = event.data.len();
                        let event_data = if let Some(ref event_type) = event.event_type {
                            format!("event: {}\ndata: {}", event_type, event.data)
                        } else {
                            event.data
                        };
                        let msg = crate::state::StreamMessage {
                            id: Uuid::new_v4().to_string(),
                            timestamp: chrono::Utc::now().timestamp_millis(),
                            direction: crate::state::StreamDirection::Inbound,
                            message_type: crate::state::StreamMessageType::SseEvent,
                            data: event_data,
                            is_base64: false,
                            size: event_len,
                        };
                        app_state.emit_stream_message(&crate::state::StreamMessageEvent {
                            connection_id: connection_id.clone(),
                            message: msg,
                        });
                    }
                }
                if is_eos {
                    sent_eos = true;
                    break;
                }
            }
        }
        if !sent_eos && stream_error.is_none() {
            let _ = send_stream.send_data(Bytes::new(), true);
        }
    }

    if capture {
        app_state.emit_stream_ended(&crate::state::StreamEndedEvent {
            connection_id: connection_id.clone(),
            message_count,
            total_bytes,
            duration_ms: start_time.elapsed().as_millis() as u64,
            close_reason: stream_error.clone(),
        });
        let event_type = if stream_error.is_some() {
            RequestEventType::Error
        } else {
            RequestEventType::Completed
        };
        app_state.emit_request_event_owned(CapturedRequestEvent {
            id: connection_id.clone(),
            event_type,
            data: CapturedRequestData {
                id: connection_id,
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
                response_size: Some(total_bytes),
                error: stream_error.clone(),
                tls_version: meta.tls_version,
                remote_addr: meta.remote_addr,
                ..Default::default()
            },
        });
    }

    if let Some(err) = stream_error {
        return Err(PostGateError::Proxy(err));
    }
    Ok(())
}
