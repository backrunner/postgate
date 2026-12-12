mod body;
mod chain;
mod direct_response;
pub(crate) mod error_page;
mod forward;
mod handler;
mod headers;
mod http2;
mod passthrough;
#[cfg(feature = "quic")]
mod quic;
mod resource;
mod server;
mod sse;
mod throttle;
mod tls;
mod tunnel;
mod upstream;
mod websocket;

pub use body::{BodyStorage, CapturedBody};
#[allow(unused_imports)]
pub use forward::ForwardTarget;
pub use server::{ProxyConfig, ProxyServer, ProxyStatus};

#[cfg(test)]
mod perf_benchmarks {
    use super::body::{BodyStorage, CapturedBody};
    use super::headers::{
        build_forward_request_headers, build_forward_response_headers, headermap_to_flat,
    };
    use super::sse::SseParser;
    use crate::cert::CertificateAuthority;
    use crate::rules::{parse_rules, ResponseModification, RuleEngine, RuleGroup};
    use bytes::Bytes;
    use hyper::header::{HeaderMap, HeaderName, HeaderValue};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Instant;

    fn sample_request_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in [
            ("host", "api.example.com"),
            ("connection", "keep-alive"),
            ("user-agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36"),
            ("accept", "application/json, text/plain, */*"),
            ("accept-encoding", "gzip, deflate, br, zstd"),
            ("accept-language", "en-US,en;q=0.9,zh-CN;q=0.8"),
            ("cache-control", "no-cache"),
            ("origin", "https://app.example.com"),
            ("referer", "https://app.example.com/dashboard"),
            ("sec-fetch-dest", "empty"),
            ("sec-fetch-mode", "cors"),
            ("sec-fetch-site", "same-site"),
            ("x-request-id", "req-0123456789abcdef"),
            ("cookie", "sid=abcdef0123456789"),
            ("cookie", "theme=dark"),
            ("cookie", "locale=zh-CN"),
        ] {
            h.append(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    fn sample_response_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in [
            ("content-type", "application/json; charset=utf-8"),
            ("content-length", "4096"),
            ("cache-control", "private, max-age=60"),
            ("date", "Fri, 12 Dec 2026 05:00:00 GMT"),
            ("etag", "\"w/1234567890\""),
            ("server", "nginx/1.27"),
            ("vary", "Accept-Encoding, Origin"),
            ("x-trace-id", "trace-abcdef0123456789"),
            ("set-cookie", "a=1; Path=/; HttpOnly"),
            ("set-cookie", "b=2; Path=/; Secure"),
        ] {
            h.append(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[tokio::test]
    #[ignore = "manual performance benchmark"]
    async fn benchmark_proxy_engine_subsystems() {
        // 1. Rule engine: empty / zero rules
        {
            let engine = RuleEngine::new();
            let headers = HashMap::new();
            let iters = 200_000;
            let start = Instant::now();
            for _ in 0..iters {
                let m = engine.match_request(
                    "GET",
                    "api.example.com",
                    "/v1/users?page=1&limit=20",
                    "https",
                    443,
                    &headers,
                );
                assert!(m.is_empty());
            }
            let elapsed = start.elapsed();
            println!(
                "[bench] rule_match_empty: {} iters in {:?} ({:.0} ops/s)",
                iters,
                elapsed,
                iters as f64 / elapsed.as_secs_f64()
            );
        }

        // 2. Rule engine: regex includeFilter + wildcard rules
        {
            let engine = RuleEngine::new();
            let raw = r#"
v.qq.com localhost:8080 includeFilter:///https?:\/\/v\.qq\.com\/(@|packages|common|node_modules|src|x\/(cover|page|skeleton)|__vite_hmr)/i
*.api.example.com 127.0.0.1:3000 excludeFilter:///\.(png|jpg|gif|woff2)$/i
^https://**.static.example.com/assets/** 127.0.0.1:3001
"#;
            let rules = parse_rules(raw).unwrap();
            engine.upsert_group(RuleGroup {
                id: "bench-filters".into(),
                name: "bench".into(),
                folder: None,
                enabled: true,
                priority: 0,
                rules,
                raw_content: raw.into(),
                created_at: 0,
                updated_at: 0,
                inline_values: HashMap::new(),
            });
            let headers = HashMap::new();
            let iters = 20_000;
            let start = Instant::now();
            for _ in 0..iters {
                let m1 = engine.match_request(
                    "GET",
                    "v.qq.com",
                    "/x/cover/abc/def.html",
                    "https",
                    443,
                    &headers,
                );
                assert_eq!(m1.len(), 1);
                let m2 = engine.match_request(
                    "GET",
                    "cdn.static.example.com",
                    "/assets/js/app.js",
                    "https",
                    443,
                    &headers,
                );
                assert_eq!(m2.len(), 1);
            }
            let elapsed = start.elapsed();
            println!(
                "[bench] rule_match_regex_wildcard: {} pairs in {:?} ({:.0} pairs/s)",
                iters,
                elapsed,
                iters as f64 / elapsed.as_secs_f64()
            );
        }

        // 3. Header flattening + request/response forwarding rebuild
        {
            let req_hm = sample_request_headers();
            let resp_hm = sample_response_headers();
            let iters = 100_000;
            let start = Instant::now();
            for _ in 0..iters {
                let req_flat = headermap_to_flat(&req_hm);
                let fwd_req = build_forward_request_headers(&req_hm, &req_flat, &req_flat, &[]);
                assert!(fwd_req.len() > 5);
                let resp_flat = headermap_to_flat(&resp_hm);
                let modif = ResponseModification {
                    headers: resp_flat.clone(),
                    ..Default::default()
                };
                let fwd_resp = build_forward_response_headers(&resp_hm, &resp_flat, &modif, None);
                assert!(fwd_resp.len() > 5);
            }
            let elapsed = start.elapsed();
            println!(
                "[bench] header_pipeline: {} req+resp in {:?} ({:.0} ops/s)",
                iters,
                elapsed,
                iters as f64 / elapsed.as_secs_f64()
            );
        }

        // 4. MITM cert generation: 20 unique cold hosts
        {
            let ca = Arc::new(CertificateAuthority::new().unwrap());
            let start = Instant::now();
            for i in 0..20 {
                let _ = ca
                    .get_cert_for_host(&format!("cold-{i}.example.com"))
                    .unwrap();
            }
            let elapsed = start.elapsed();
            println!(
                "[bench] cert_gen_20_cold: {:?} ({:.2} ms/cert)",
                elapsed,
                elapsed.as_secs_f64() * 1000.0 / 20.0
            );

            // Concurrent 16-way same-host burst
            let start = Instant::now();
            let mut handles = Vec::with_capacity(16);
            for _ in 0..16 {
                let ca = Arc::clone(&ca);
                handles.push(tokio::task::spawn_blocking(move || {
                    ca.get_cert_for_host("burst.example.com").unwrap()
                }));
            }
            for h in handles {
                let _ = h.await.unwrap();
            }
            let elapsed = start.elapsed();
            println!("[bench] cert_gen_16x_same_host_burst: {:?}", elapsed);
        }

        // 5. BodyStorage eviction throughput at capacity (cap=2000, 5000 inserts)
        {
            let storage = BodyStorage::with_limits(2_000, 500 * 1024 * 1024);
            let payload = Bytes::from(vec![b'a'; 1024]);
            let start = Instant::now();
            for i in 0..5_000 {
                storage
                    .store_response_body(
                        &format!("req-{i}"),
                        CapturedBody::new(payload.clone(), false),
                    )
                    .await;
            }
            let elapsed = start.elapsed();
            println!(
                "[bench] body_storage_evict_5k: {:?} ({:.0} inserts/s)",
                elapsed,
                5_000.0 / elapsed.as_secs_f64()
            );
        }

        // 6. SSE parser multi-line chunk (2,000 events in one chunk)
        {
            let mut chunk = String::new();
            for i in 0..2_000 {
                chunk.push_str(&format!("event: msg\ndata: payload-line-{i}\n\n"));
            }
            let bytes = chunk.as_bytes();
            let iters = 50;
            let start = Instant::now();
            for _ in 0..iters {
                let mut parser = SseParser::new();
                let events = parser.feed(bytes);
                assert_eq!(events.len(), 2_000);
            }
            let elapsed = start.elapsed();
            println!(
                "[bench] sse_parser_2k_events: {}x in {:?} ({:.2} ms/chunk)",
                iters,
                elapsed,
                elapsed.as_secs_f64() * 1000.0 / iters as f64
            );
        }
    }
}
