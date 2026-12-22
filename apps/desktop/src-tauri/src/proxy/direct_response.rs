use crate::debug::ScriptInjector;
use crate::plugin::{PluginRequest, PluginRequestContext, PluginResponse};
use crate::proxy::body::{decompress_body_bounded, MAX_DECOMPRESSED_BODY_SIZE};
use crate::proxy::headers::{
    build_forward_response_headers, bytes_equal_fast, flat_to_headermap, headermap_to_flat,
};
use crate::rules::{
    apply_response_rules_with_values, persist_response_writes, MatchedRule, PluginHandlerInfo,
    ResolveCtx, ResponseModification, ResponseWriteContext,
};
use crate::state::AppState;
use bytes::Bytes;
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use std::collections::HashMap;
use std::sync::Arc;

pub struct DirectResponseContext<'a, 'r> {
    pub matched_rules: &'a [MatchedRule],
    /// The request as the client sent it, which is what rule filters refer to.
    pub original_url: &'a str,
    pub original_method: &'a str,
    pub method: &'a str,
    pub request_headers: &'a HashMap<String, String>,
    pub status: u16,
    pub response_headers: HashMap<String, String>,
    pub body: Bytes,
    pub resolve_ctx: &'a ResolveCtx<'r>,
    pub force_res_write: bool,
    pub debug_port: u16,
}

pub struct FinalizedDirectResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub flat_headers: HashMap<String, String>,
    pub body: Bytes,
    pub speed_kbps: Option<u64>,
}

pub struct BufferedUpstreamContext<'a, 'r> {
    pub app_state: &'a Arc<AppState>,
    pub matched_rules: &'a [MatchedRule],
    /// The request as the client sent it, which is what rule filters refer to.
    pub original_url: &'a str,
    pub original_method: &'a str,
    pub request_id: &'a str,
    pub timestamp: i64,
    pub url: &'a str,
    pub host: &'a str,
    pub path: &'a str,
    pub method: &'a str,
    pub request_headers: &'a HashMap<String, String>,
    pub request_body: &'a Bytes,
    pub upstream_status: u16,
    pub original_resp_headers: &'a HeaderMap,
    pub upstream_headers: &'a HashMap<String, String>,
    pub raw_body: &'a Bytes,
    pub response_content_type: Option<&'a str>,
    pub resolve_ctx: &'a ResolveCtx<'r>,
    pub plugin: Option<&'a PluginHandlerInfo>,
    pub force_res_write: bool,
    pub debug_port: u16,
}

pub struct FinalizedUpstreamResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub flat_headers: HashMap<String, String>,
    pub body: Bytes,
    pub speed_kbps: Option<u64>,
}

/// Run response-stage rules for responses authored inside the proxy itself
/// (status/file/redirect/plugin handleRequest). Whistle wraps `res.response`
/// in its response inspector, so these direct responses still observe
/// resHeaders/resBody/resWrite/debug/resDelay/resSpeed.
pub async fn finalize_direct_response(
    ctx: DirectResponseContext<'_, '_>,
) -> FinalizedDirectResponse {
    let content_type = ctx.response_headers.get("content-type").cloned();
    let response_modification = apply_response_rules_with_values(
        ctx.matched_rules,
        ctx.original_url,
        ctx.original_method,
        ctx.request_headers,
        &ctx.response_headers,
        ctx.status,
        Some(&ctx.body),
        content_type.as_deref(),
        ctx.resolve_ctx,
    );

    if let Some(delay_ms) = response_modification.delay_ms {
        tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
    }

    let final_status = response_modification.status_code.unwrap_or(ctx.status);
    let mut final_body = response_modification.body.clone().unwrap_or(ctx.body);

    if response_modification.inject_debug {
        let injector = ScriptInjector::new(ctx.debug_port);
        if let Ok(html) = std::str::from_utf8(&final_body) {
            if !ScriptInjector::is_already_injected(html) {
                final_body = Bytes::from(injector.inject_into_html(html));
            }
        }
    }

    let mut modified_for_finalize = ResponseModification {
        headers: response_modification.headers.clone(),
        headers_to_remove: response_modification.headers_to_remove.clone(),
        cookies: response_modification.cookies.clone(),
        ..Default::default()
    };
    modified_for_finalize.status_code = response_modification.status_code;

    let base_headers = flat_to_headermap(&ctx.response_headers);
    let mut final_header_map = build_forward_response_headers(
        &base_headers,
        &ctx.response_headers,
        &modified_for_finalize,
        Some(final_body.len()),
    );
    final_header_map.remove("content-encoding");
    final_header_map.remove("transfer-encoding");
    final_header_map.remove("content-length");
    if let Ok(value) = HeaderValue::from_str(&final_body.len().to_string()) {
        final_header_map.insert(HeaderName::from_static("content-length"), value);
    }
    let final_flat_headers = headermap_to_flat(&final_header_map);

    persist_response_writes(
        &response_modification.write_files,
        ResponseWriteContext {
            method: ctx.method,
            status: final_status,
            headers: &final_flat_headers,
            body: &final_body,
            force: ctx.force_res_write,
        },
    );

    FinalizedDirectResponse {
        status: final_status,
        headers: final_header_map,
        flat_headers: final_flat_headers,
        body: final_body,
        speed_kbps: response_modification.speed_kbps.filter(|&k| k > 0),
    }
}

/// Shared buffered upstream response pipeline across HTTP/1, HTTPS/1.1, and HTTP/2:
/// 1. Decompresses `gzip`/`deflate`/`br`/`zstd` upstream payloads before rule/plugin/debug
///    evaluation so HTML/JS/CSS/JSON rewrites and `debug://` injection work on compressed sites.
/// 2. Feeds rule-modified status, headers, and body into `plugin.handleResponse` so plugins
///    chain on top of Whistle response rules instead of clobbering them.
/// 3. Diffs plugin header edits against pre-plugin headers so untouched multi-value
///    `Set-Cookie` headers from `original_resp_headers` remain intact.
pub async fn finalize_buffered_upstream_response(
    ctx: BufferedUpstreamContext<'_, '_>,
) -> FinalizedUpstreamResponse {
    let content_encoding = ctx.upstream_headers.get("content-encoding").map(String::as_str);
    let decompressed = decompress_body_bounded(
        ctx.raw_body,
        content_encoding,
        MAX_DECOMPRESSED_BODY_SIZE,
    );
    let working_body = decompressed.as_ref().unwrap_or(ctx.raw_body);

    let mut response_modification = apply_response_rules_with_values(
        ctx.matched_rules,
        ctx.original_url,
        ctx.original_method,
        ctx.request_headers,
        ctx.upstream_headers,
        ctx.upstream_status,
        Some(working_body),
        ctx.response_content_type,
        ctx.resolve_ctx,
    );

    let mut final_status = response_modification
        .status_code
        .unwrap_or(ctx.upstream_status);
    let mut working_final_body: Bytes = response_modification
        .body
        .clone()
        .unwrap_or_else(|| working_body.clone());

    if let Some(plugin_info) = ctx.plugin {
        let mut pre_plugin_headers = build_effective_flat_headers(
            &response_modification.headers,
            &response_modification.headers_to_remove,
        );
        if decompressed.is_some() {
            pre_plugin_headers.remove("content-encoding");
            pre_plugin_headers.remove("transfer-encoding");
        }

        let plugin_request = PluginRequest {
            id: ctx.request_id.to_string(),
            method: ctx.method.to_string(),
            url: ctx.url.to_string(),
            host: ctx.host.to_string(),
            path: ctx.path.to_string(),
            query: extract_query_params(ctx.url),
            headers: ctx.request_headers.clone(),
            body: Some(base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                ctx.request_body,
            )),
            body_base64: true,
            timestamp: ctx.timestamp,
        };

        let plugin_response = PluginResponse {
            status: final_status,
            headers: pre_plugin_headers.clone(),
            body: Some(base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                &working_final_body,
            )),
            body_base64: true,
        };

        let plugin_context = PluginRequestContext {
            rule_config: match &plugin_info.config {
                serde_json::Value::Object(map) => {
                    map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                }
                _ => HashMap::new(),
            },
            matched_pattern: ctx.url.to_string(),
        };

        let plugin_handle = ctx.app_state.plugin_call_handle(&plugin_info.name).await;
        match match plugin_handle {
            Ok(handle) => {
                handle
                    .handle_response(plugin_request, plugin_response, plugin_context)
                    .await
            }
            Err(e) => Err(e),
        } {
            Ok(modified) => {
                if modified.status != final_status {
                    final_status = modified.status;
                }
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
                if let Some(decoded) = decoded_body {
                    if !bytes_equal_fast(&decoded, &working_final_body) {
                        working_final_body = decoded;
                    }
                } else if !working_final_body.is_empty() {
                    working_final_body = Bytes::new();
                }

                merge_plugin_header_changes(
                    &pre_plugin_headers,
                    &modified.headers,
                    &mut response_modification,
                );
            }
            Err(e) => {
                tracing::warn!(
                    "Plugin handleResponse failed for {}: {}",
                    plugin_info.name,
                    e
                );
            }
        }
    }

    if let Some(delay_ms) = response_modification.delay_ms {
        tokio::time::sleep(tokio::time::Duration::from_millis(delay_ms)).await;
    }

    if response_modification.inject_debug {
        let injector = ScriptInjector::new(ctx.debug_port);
        if let Ok(html) = std::str::from_utf8(&working_final_body) {
            if !ScriptInjector::is_already_injected(html) {
                working_final_body = Bytes::from(injector.inject_into_html(html));
            }
        }
    }

    let body_was_modified = !bytes_equal_fast(&working_final_body, working_body);
    // `resWrite://` stores readable content, not the compressed transfer form.
    let written_body = working_final_body.clone();
    let wire_body = if body_was_modified {
        working_final_body
    } else {
        ctx.raw_body.clone()
    };

    let final_header_map = build_forward_response_headers(
        ctx.original_resp_headers,
        ctx.upstream_headers,
        &response_modification,
        body_was_modified.then_some(wire_body.len()),
    );
    let final_flat_headers = headermap_to_flat(&final_header_map);

    persist_response_writes(
        &response_modification.write_files,
        ResponseWriteContext {
            method: ctx.method,
            status: final_status,
            headers: &final_flat_headers,
            body: &written_body,
            force: ctx.force_res_write,
        },
    );

    FinalizedUpstreamResponse {
        status: final_status,
        headers: final_header_map,
        flat_headers: final_flat_headers,
        body: wire_body,
        speed_kbps: response_modification.speed_kbps.filter(|&k| k > 0),
    }
}

fn build_effective_flat_headers(
    headers: &HashMap<String, String>,
    removed: &[String],
) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    for name in removed {
        out.remove(&name.to_ascii_lowercase());
    }
    out
}

fn merge_plugin_header_changes(
    pre_plugin: &HashMap<String, String>,
    post_plugin: &HashMap<String, String>,
    modification: &mut ResponseModification,
) {
    let normalized_post: HashMap<String, String> = post_plugin
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();

    if normalized_post == *pre_plugin {
        return;
    }

    for key in pre_plugin.keys() {
        if !normalized_post.contains_key(key) {
            modification.headers.remove(key);
            if !modification
                .headers_to_remove
                .iter()
                .any(|r| r.eq_ignore_ascii_case(key))
            {
                modification.headers_to_remove.push(key.clone());
            }
        }
    }

    for (key, val) in normalized_post {
        if pre_plugin.get(&key) != Some(&val) {
            modification
                .headers_to_remove
                .retain(|r| !r.eq_ignore_ascii_case(&key));
            modification.headers.insert(key, val);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{parse_rules, RuleEngine, RuleGroup};
    use std::io::Write;

    #[tokio::test]
    async fn compressed_gzip_html_supports_debug_and_append_and_preserves_multi_set_cookie() {
        let dir = tempfile::tempdir().unwrap();
        let app_state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());

        let raw_rules = "example.com htmlAppend://<footer>injected</footer> debug:// resHeaders://(X-Rule=1)";
        let rules = parse_rules(raw_rules).unwrap();
        let engine = RuleEngine::new();
        engine.upsert_group(RuleGroup {
            id: "g1".into(),
            name: "g1".into(),
            folder: None,
            enabled: true,
            priority: 0,
            rules,
            raw_content: raw_rules.into(),
            created_at: 0,
            updated_at: 0,
            inline_values: HashMap::new(),
        });
        let matched = engine.match_request("GET", "example.com", "/", "https", 443, &HashMap::new());

        let plain_html = b"<html><head></head><body><h1>Hello</h1></body></html>";
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(plain_html).unwrap();
        let gz_body = Bytes::from(gz.finish().unwrap());

        let mut orig_headers = HeaderMap::new();
        orig_headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        orig_headers.insert(
            HeaderName::from_static("content-encoding"),
            HeaderValue::from_static("gzip"),
        );
        orig_headers.append(
            HeaderName::from_static("set-cookie"),
            HeaderValue::from_static("a=1; Path=/"),
        );
        orig_headers.append(
            HeaderName::from_static("set-cookie"),
            HeaderValue::from_static("b=2; Path=/; HttpOnly"),
        );
        let upstream_flat = headermap_to_flat(&orig_headers);

        let finalized = finalize_buffered_upstream_response(BufferedUpstreamContext {
            app_state: &app_state,
            original_url: "https://example.com/",
            original_method: "GET",
            matched_rules: &matched,
            request_id: "req-1",
            timestamp: 0,
            url: "https://example.com/",
            host: "example.com",
            path: "/",
            method: "GET",
            request_headers: &HashMap::new(),
            request_body: &Bytes::new(),
            upstream_status: 200,
            original_resp_headers: &orig_headers,
            upstream_headers: &upstream_flat,
            raw_body: &gz_body,
            response_content_type: Some("text/html; charset=utf-8"),
            resolve_ctx: &ResolveCtx::disabled(),
            plugin: None,
            force_res_write: false,
            debug_port: 9229,
        })
        .await;

        let html_out = std::str::from_utf8(&finalized.body).expect("decompressed valid UTF-8 HTML");
        assert!(html_out.contains("<h1>Hello</h1>"));
        assert!(html_out.contains("<footer>injected</footer>"));
        assert!(ScriptInjector::is_already_injected(html_out));
        assert!(finalized.headers.get("content-encoding").is_none());
        assert_eq!(
            finalized.headers.get("x-rule").and_then(|v| v.to_str().ok()),
            Some("1")
        );
        let cookies: Vec<&str> = finalized
            .headers
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        assert_eq!(cookies, vec!["a=1; Path=/", "b=2; Path=/; HttpOnly"]);
    }

    #[test]
    fn merge_plugin_header_changes_preserves_untouched_headers_and_tracks_removals() {
        let pre = HashMap::from([
            ("content-type".to_string(), "text/html".to_string()),
            ("set-cookie".to_string(), "a=1".to_string()),
            ("x-remove-me".to_string(), "old".to_string()),
        ]);
        let post = HashMap::from([
            ("content-type".to_string(), "text/html".to_string()),
            ("set-cookie".to_string(), "a=1".to_string()),
            ("X-Added".to_string(), "plugin".to_string()),
        ]);
        let mut modification = ResponseModification {
            headers: pre.clone(),
            ..Default::default()
        };
        merge_plugin_header_changes(&pre, &post, &mut modification);
        assert_eq!(
            modification.headers.get("x-added").map(String::as_str),
            Some("plugin")
        );
        assert!(modification
            .headers_to_remove
            .contains(&"x-remove-me".to_string()));
        assert_eq!(
            modification.headers.get("set-cookie").map(String::as_str),
            Some("a=1")
        );
    }
}
