use crate::cert::CertificateAuthority;
use crate::error::{PostGateError, Result};
use crate::plugin::{PluginRequest, PluginRequestContext};
use crate::proxy::body::{collect_body, CapturedBody, RequestCapturingBody, MAX_BODY_SIZE};
use crate::proxy::dns::DNS_HOST_OVERRIDE;
use crate::proxy::error_page::ProxyErrorKind;
use crate::proxy::forward::path_and_query_from_url;
use crate::proxy::handler::{
    build_box_response, is_self_proxy_loop, prefetch_response_remote_resources,
    resolve_upstream_target, ProxyContext, SseCapturingBody, SseCompleteMeta,
};
use crate::proxy::headers::{
    apply_headers_to_response_builder, apply_owned_headers_to_response_builder,
    build_forward_request_headers_with_host, build_forward_response_headers, headermap_to_flat,
    strip_hop_by_hop_request_headers, sync_request_body_headers,
};
use crate::proxy::passthrough::{PassthroughCapturingBody, PassthroughMeta, PassthroughTimingBase};
use crate::proxy::sse;
use crate::proxy::throttle::{ThrottleConfig, ThrottledBody};
use crate::proxy::upstream::{UpstreamTimingSample, UPSTREAM_TIMING};
use crate::proxy::websocket;
use crate::rules::{
    apply_request_rules_with_values, apply_response_rules_with_values, feature, is_enabled,
    persist_request_writes, remote_resource_urls_for_request,
    rules_have_response_actions, rules_may_short_circuit_request, rules_may_use_values,
    rules_require_request_body, rules_require_response_body_for_response, RequestWriteContext,
    ResolveCtx, ResolvedResources,
};
use crate::state::{CapturedRequestData, CapturedRequestEvent, RequestEventType};
use crate::values::RequestCtx;
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Empty, Full};
use hyper::body::{Body as HyperBody, Incoming};
use hyper::header::HeaderMap;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::Uuid;

use super::tls::{tls_version_string, TlsAcceptor};

/// Handle a tunneled HTTPS connection with MITM
/// Takes a TokioIo-wrapped stream for hyper interoperability
pub async fn tunnel_connection<S>(
    upgraded: TokioIo<S>,
    acceptor: TlsAcceptor,
    host: &str,
    port: u16,
    _ca: Arc<CertificateAuthority>,
    ctx: Arc<ProxyContext>,
    client_ip: String,
) -> Result<()>
where
    TokioIo<S>: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    // Accept TLS from client - TokioIo<S> implements AsyncRead/AsyncWrite
    let tls_stream = acceptor.accept(upgraded).await?;

    // Get the negotiated TLS version and ALPN from the client connection
    let (tls_version, alpn) = {
        let (_, server_conn) = tls_stream.get_ref();
        let version = tls_version_string(server_conn.protocol_version());
        let alpn = server_conn.alpn_protocol().map(|p| p.to_vec());
        (version, alpn)
    };

    let host = host.to_string();

    // Route to HTTP/2 or HTTP/1.1 based on ALPN
    if super::http2::should_use_http2(alpn.as_deref()) {
        super::http2::handle_http2_connection(tls_stream, host, port, ctx, tls_version, client_ip)
            .await
    } else {
        let io = TokioIo::new(tls_stream);
        let ctx_clone = ctx.clone();
        let client_ip = client_ip.clone();

        // Handle HTTP over TLS
        http1::Builder::new()
            .preserve_header_case(true)
            .title_case_headers(true)
            .serve_connection(
                io,
                service_fn(move |req| {
                    let host = host.clone();
                    let ctx = ctx_clone.clone();
                    let tls_ver = tls_version.clone();
                    let client_ip = client_ip.clone();
                    async move {
                        handle_https_request(req, &host, port, ctx, &tls_ver, &client_ip).await
                    }
                }),
            )
            .with_upgrades()
            .await
            .map_err(|e| PostGateError::Proxy(format!("HTTPS tunnel error: {}", e)))
    }
}

/// Handle an HTTPS request after TLS termination
async fn handle_https_request(
    req: Request<Incoming>,
    host: &str,
    port: u16,
    ctx: Arc<ProxyContext>,
    tls_version: &str,
    client_ip: &str,
) -> std::result::Result<Response<BoxBody<Bytes, hyper::Error>>, hyper::Error> {
    let request_id = Uuid::new_v4().to_string();
    let start_time = std::time::Instant::now();
    let timestamp = chrono::Utc::now().timestamp_millis();

    let method = req.method().clone();
    let method_str = method.to_string();
    let path = req
        .uri()
        .path_and_query()
        .map(|pq| pq.to_string())
        .unwrap_or_else(|| "/".to_string());
    // Build URL - omit default port (443 for HTTPS) for cleaner display
    let url = if port == 443 {
        format!("https://{}{}", host, path)
    } else {
        format!("https://{}:{}{}", host, port, path)
    };

    let request_headers: HashMap<String, String> = headermap_to_flat(req.headers());
    let content_type = request_headers.get("content-type").cloned();
    let is_websocket = websocket::is_websocket_upgrade(&request_headers);

    // Match rules - now returns MatchedRule with remaining_path
    let rule_match_start = std::time::Instant::now();
    let matched_rules = ctx.rule_engine.match_request_with_client_ip(
        &method_str,
        host,
        &path,
        if is_websocket { "wss" } else { "https" },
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

    if is_websocket {
        let original_request_headers = req.headers().clone();
        let base_ws_url = websocket::build_ws_url(host, port, &path, true);

        let request_modification = if !matched_rules.is_empty() {
            let _ = ctx.app_state.ensure_values_loaded().await;
            let query_map = super::handler::tunnel_value_helpers::query_map(&base_ws_url);
            let cookie_map = super::handler::tunnel_value_helpers::cookie_map(&request_headers);
            let now_ms = chrono::Utc::now().timestamp_millis();
            let values_ctx = RequestCtx {
                url: &base_ws_url,
                method: &method_str,
                client_ip,
                req_headers: &request_headers,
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
                &method_str,
                &request_headers,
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
                Full::new(Bytes::new()).map_err(|_| unreachable!()).boxed(),
            ));
        }

        if let Some(delay_ms) = request_modification.delay_ms {
            tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
        }

        let resolved = match resolve_upstream_target(
            &base_ws_url,
            host,
            port,
            "wss",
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
                return Ok(html_error_response(
                    502,
                    ProxyErrorKind::Request,
                    &e.to_string(),
                ));
            }
        };

        if is_self_proxy_loop(&resolved.url, ctx.listen_port.load(Ordering::Relaxed)) {
            return Ok(html_error_response(
                508,
                ProxyErrorKind::Request,
                "WebSocket proxy loop detected: target resolves back to PostGate listener port",
            ));
        }

        let forward_headers = if !matched_rules.is_empty() {
            build_forward_request_headers_with_host(
                &original_request_headers,
                &request_headers,
                &request_modification.headers,
                &request_modification.headers_to_remove,
                true,
                resolved.fallback_host_header.as_deref(),
            )
        } else {
            original_request_headers
        };
        let display_path = path_and_query_from_url(&resolved.url).unwrap_or(path);
        let display_host = url::Url::parse(&resolved.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_else(|| host.to_string());

        let capture =
            matched_rules.is_empty() || crate::rules::capture_enabled(&request_modification);
        let meta = websocket::WebSocketCaptureMeta {
            request_id,
            timestamp,
            method: method_str,
            url: resolved.url.clone(),
            host: display_host,
            path: display_path,
            request_headers: headermap_to_flat(&forward_headers),
            matched_rules: matched_rule_ids,
            tls_version: Some(tls_version.to_string()),
            remote_addr: Some(client_ip.to_string()),
            capture,
        };

        return match websocket::handle_hyper_upgrade(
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
            Err(e) => Ok(html_error_response(
                502,
                ProxyErrorKind::Upstream,
                &e.to_string(),
            )),
        };
    }

    // Buffer only when request-stage actions need body bytes. Otherwise the
    // client body stays streaming all the way into the pooled upstream client.
    let (parts, body) = req.into_parts();
    let buffer_request_body = has_matched_rules
        && (rules_require_request_body(&matched_rules)
            || rules_may_short_circuit_request(&matched_rules));
    let (request_body, streaming_body) = if buffer_request_body {
        let request_body = match collect_body(body, MAX_BODY_SIZE).await {
            Ok(body) => body,
            Err(error) => {
                tracing::error!("Failed to collect request body: {error}");
                return Ok(html_error_response(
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

    // `enable://abort` — drop the HTTPS connection without responding. The
    // browser will see a closed TLS tunnel and report ERR_CONNECTION_CLOSED
    // or similar, which matches whistle's abort semantics.
    if has_matched_rules && crate::rules::should_abort(&request_modification) {
        tracing::debug!("abort:// matched for {}; closing h1-TLS stream", url);
        return Ok(build_box_response(
            Response::builder()
                .status(444)
                .header("connection", "close"),
            Full::new(Bytes::new()).map_err(|_| unreachable!()).boxed(),
        ));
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
        tracing::error!("Failed to apply HTTPS URL modifications for {}: {}", url, e);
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
                protocol: "https".to_string(),
                content_type: content_type.clone(),
                matched_rules: matched_rule_ids.clone(),
                tls_version: Some(tls_version.to_string()),
                remote_addr: Some(client_ip.to_string()),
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
                    id: request_id,
                    timestamp,
                    method: final_method_str,
                    url: display_url,
                    host: host.to_string(),
                    path: display_path,
                    request_headers: Some(request_headers),
                    response_status: Some(final_response.status),
                    response_headers: Some(final_response.flat_headers.clone()),
                    duration_ms: Some(duration),
                    matched_rules: matched_rule_ids,
                    protocol: "https".to_string(),
                    content_type: final_response.flat_headers.get("content-type").cloned(),
                    request_size: request_size.load(Ordering::Relaxed),
                    response_size: Some(final_response.body.len() as u64),
                    tls_version: Some(tls_version.to_string()),
                    remote_addr: Some(client_ip.to_string()),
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
                            id: request_id,
                            timestamp,
                            method: final_method_str,
                            url: display_url,
                            host: host.to_string(),
                            path: display_path,
                            request_headers: Some(request_headers),
                            response_status: Some(final_response.status),
                            response_headers: Some(final_response.flat_headers.clone()),
                            duration_ms: Some(duration),
                            matched_rules: matched_rule_ids,
                            protocol: "https".to_string(),
                            content_type: final_response.flat_headers.get("content-type").cloned(),
                            request_size: request_size.load(Ordering::Relaxed),
                            response_size: Some(final_response.body.len() as u64),
                            tls_version: Some(tls_version.to_string()),
                            remote_addr: Some(client_ip.to_string()),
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
                        protocol: "https".to_string(),
                        request_size: request_size.load(Ordering::Relaxed),
                        error: Some(loop_msg.clone()),
                        tls_version: Some(tls_version.to_string()),
                        remote_addr: Some(client_ip.to_string()),
                        ..Default::default()
                    },
                });
            }
            return Ok(html_error_response(508, ProxyErrorKind::Request, &loop_msg));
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

    // Always issue a streaming upstream request first, then decide after
    // inspecting actual response `(status, headers, Content-Type)` whether
    // body buffering is actually needed!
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

    let (parts, body) = match stream_result {
        Ok(pair) => pair,
        Err(e) => {
            let duration = start_time.elapsed().as_millis() as u64;
            tracing::error!("Forward error: {}", e);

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
                        protocol: "https".to_string(),
                        request_size: request_size.load(Ordering::Relaxed),
                        error: Some(e.to_string()),
                        tls_version: Some(tls_version.to_string()),
                        remote_addr: Some(client_ip.to_string()),
                        ..Default::default()
                    },
                });
            }

            return Ok(html_error_response(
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

    // 1. Live SSE streaming over HTTPS/1.1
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
        let wrapped = SseCapturingBody::new_with_meta(
            body,
            request_id,
            ctx.app_state.clone(),
            capture,
            Some(SseCompleteMeta {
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
            }),
        );
        let builder = Response::builder().status(final_status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        return Ok(build_box_response(builder, wrapped.boxed()));
    }

    // 2. Fast streaming path when no matched rule has response-stage actions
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
                url: display_url,
                host: host.to_string(),
                path: display_path,
                request_headers,
                response_status: status,
                response_headers: final_headers,
                matched_rules: matched_rule_ids,
                protocol: "https".to_string(),
                content_type: raw_response_ct,
                request_size: request_size.clone(),
                start_time,
                timing_base: Some(timing_base),
                persistence_enabled: ctx.app_state.is_persistence_enabled(),
                tls_version: Some(tls_version.to_string()),
                remote_addr: Some(client_ip.to_string()),
                capture,
            },
            ctx.app_state.clone(),
            ctx.body_storage.clone(),
        );
        let builder = Response::builder().status(status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        return Ok(build_box_response(builder, wrapped.boxed()));
    }

    // 3. Deferred response-body decision
    let original_resp_headers = parts.headers;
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
        let final_header_map: HeaderMap = build_forward_response_headers(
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
        if let Some(delay_ms) = response_modification.delay_ms {
            tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
        }
        let wrapped = PassthroughCapturingBody::new(
            body,
            PassthroughMeta {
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
                protocol: "https".to_string(),
                content_type: raw_response_ct,
                request_size: request_size.clone(),
                start_time,
                timing_base: Some(timing_base),
                persistence_enabled: ctx.app_state.is_persistence_enabled(),
                tls_version: Some(tls_version.to_string()),
                remote_addr: Some(client_ip.to_string()),
                capture,
            },
            ctx.app_state.clone(),
            ctx.body_storage.clone(),
        );
        let builder = Response::builder().status(final_status);
        let builder = apply_owned_headers_to_response_builder(builder, final_header_map);
        return Ok(build_box_response(builder, wrapped.boxed()));
    }

    // 4. Buffering path (body-modifying rules actually apply to this response)
    let response_body = match collect_body(body, MAX_BODY_SIZE).await {
        Ok(b) => b,
        Err(e) => {
            let duration = start_time.elapsed().as_millis() as u64;
            tracing::error!("Response body read error: {}", e);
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
                        protocol: "https".to_string(),
                        request_size: request_size.load(Ordering::Relaxed),
                        error: Some(e.to_string()),
                        tls_version: Some(tls_version.to_string()),
                        remote_addr: Some(client_ip.to_string()),
                        ..Default::default()
                    },
                });
            }
            return Ok(html_error_response(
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

    let response_size = finalized.body.len() as u64;
    let duration = start_time.elapsed().as_millis() as u64;
    let timing = timing_base.build_timing(start_time);

    if capture {
        let final_body_captured = CapturedBody {
            data: finalized.body.clone(),
            size: finalized.body.len(),
            truncated: response_body.truncated,
        };
        ctx.body_storage
            .store_response_body_sync(&request_id, final_body_captured);
        ctx.app_state.persist_body(
            request_id.clone(),
            crate::proxy::body::capture_bytes(&finalized.body),
            false,
        );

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
                duration_ms: Some(duration),
                matched_rules: matched_rule_ids,
                protocol: "https".to_string(),
                content_type: finalized.flat_headers.get("content-type").cloned(),
                request_size: request_size.load(Ordering::Relaxed),
                response_size: Some(response_size),
                tls_version: Some(tls_version.to_string()),
                remote_addr: Some(client_ip.to_string()),
                timing: Some(timing),
                ..Default::default()
            },
        });
    }

    // Build final response with multi-value-preserving headers.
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

fn html_error_response(
    status: u16,
    kind: ProxyErrorKind,
    message: &str,
) -> Response<BoxBody<Bytes, hyper::Error>> {
    let body = crate::proxy::error_page::html_error_body(status, kind, message);
    let headers = crate::proxy::error_page::html_error_headers(body.len());
    let mut builder =
        Response::builder().status(hyper::StatusCode::from_u16(status).unwrap_or(hyper::StatusCode::BAD_GATEWAY));
    for (key, value) in headers {
        builder = builder.header(key, value);
    }
    build_box_response(builder, Full::new(body).map_err(|_| unreachable!()).boxed())
}

fn extract_query_params(uri: &str) -> HashMap<String, String> {
    url::Url::parse(uri)
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default()
}
