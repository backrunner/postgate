mod body;
mod chain;
mod direct_response;
pub(crate) mod dns;
pub(crate) mod error_page;
pub(crate) mod forward;
mod handler;
mod headers;
mod http2;
mod own_address;
mod passthrough;
#[cfg(feature = "quic")]
mod quic;
mod resource;
mod server;
pub(crate) mod sse;
mod throttle;
mod tls;
mod tunnel;
mod upstream;
mod websocket;

pub use body::{
    decompress_body_bounded, BodyStorage, CapturedBody, MAX_DECOMPRESSED_BODY_SIZE,
};
#[allow(unused_imports)]
pub use forward::ForwardTarget;
pub use server::{ProxyConfig, ProxyServer, ProxyStatus};

#[cfg(test)]
mod perf_benchmarks {
    use super::{ProxyConfig, ProxyServer};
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
                let fwd_req = build_forward_request_headers(&req_hm, &req_flat, &req_flat, &[], None);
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

    fn percentile_us(samples: &mut [u128], pct: f64) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        samples.sort_unstable();
        let idx = (((samples.len() - 1) as f64) * pct).round() as usize;
        samples[idx.min(samples.len() - 1)] as f64
    }

    async fn pick_free_port() -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "manual end-to-end latency benchmark"]
    async fn benchmark_proxy_e2e_latency() {
        use crate::capture_index::CaptureIndexQuery;
        use crate::state::AppState;
        use http_body_util::{BodyExt, Full, StreamBody};
        use hyper::body::Frame;
        use hyper::server::conn::http1 as server_http1;
        use hyper::service::service_fn;
        use hyper::{Request, Response};
        use hyper_util::rt::TokioIo;
        use tokio::net::{TcpListener, TcpStream};

        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        // Spawn local upstream HTTP server supporting:
        // - /fast: instant 1 KiB JSON response
        // - /trickle.bin: instant headers + 1 KiB chunk, then 80ms sleep, then 64 KiB
        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let fast_payload = Bytes::from(vec![b'j'; 1024]);
        let trickle_first = Bytes::from(vec![b'a'; 1024]);
        let trickle_second = Bytes::from(vec![b'b'; 64 * 1024]);
        let upstream_task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = up_listener.accept().await else {
                    break;
                };
                let _ = stream.set_nodelay(true);
                let fast_payload = fast_payload.clone();
                let trickle_first = trickle_first.clone();
                let trickle_second = trickle_second.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                        let fast_payload = fast_payload.clone();
                        let trickle_first = trickle_first.clone();
                        let trickle_second = trickle_second.clone();
                        async move {
                            if req.uri().path() == "/trickle.bin" {
                                let (tx, rx) = tokio::sync::mpsc::channel::<
                                    std::result::Result<Frame<Bytes>, std::convert::Infallible>,
                                >(4);
                                tokio::spawn(async move {
                                    let _ = tx.send(Ok(Frame::data(trickle_first))).await;
                                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                                    let _ = tx.send(Ok(Frame::data(trickle_second))).await;
                                });
                                let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                                    rx.recv().await.map(|item| (item, rx))
                                });
                                let body = StreamBody::new(stream).boxed();
                                return Ok::<_, std::convert::Infallible>(
                                    Response::builder()
                                        .status(200)
                                        .header("content-type", "application/octet-stream")
                                        .body(body)
                                        .unwrap(),
                                );
                            }
                            Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(200)
                                    .header("content-type", "application/json")
                                    .body(Full::new(fast_payload).boxed())
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = server_http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });

        let temp_dir = tempfile::tempdir().unwrap();
        let app_state = Arc::new(AppState::new_headless(temp_dir.path().to_path_buf()).unwrap());
        let ca = app_state.get_or_init_ca().unwrap();
        let proxy_port = pick_free_port().await;
        let config = ProxyConfig {
            port: proxy_port,
            enable_http2: true,
            enable_quic: false,
            quic_port: None,
            debug_port: 9229,
            allow_lan: false,
            max_connections_per_host: 32,
            connection_idle_timeout: 60,
        };
        let mut proxy = ProxyServer::new(
            config,
            ca,
            app_state.rule_engine.clone(),
            app_state.body_storage.clone(),
            Arc::clone(&app_state),
        );
        proxy.start().await.unwrap();

        let proxy_addr = format!("127.0.0.1:{proxy_port}");
        let fast_url = format!("http://{up_addr}/fast");
        let trickle_url = format!("http://{up_addr}/trickle.bin");

        // Helper: run N sequential requests on one keep-alive connection to the proxy.
        async fn run_keepalive_http1(
            proxy_addr: &str,
            url: &str,
            iters: usize,
        ) -> Vec<u128> {
            let stream = TcpStream::connect(proxy_addr).await.unwrap();
            let _ = stream.set_nodelay(true);
            let (mut sender, conn) =
                hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                    .await
                    .unwrap();
            tokio::spawn(async move {
                let _ = conn.await;
            });
            // Warmup 5 requests
            for _ in 0..5 {
                sender.ready().await.unwrap();
                let req = Request::get(url).body(Full::new(Bytes::new())).unwrap();
                let resp = sender.send_request(req).await.unwrap();
                let _ = resp.into_body().collect().await.unwrap();
            }
            let mut latencies = Vec::with_capacity(iters);
            for _ in 0..iters {
                sender.ready().await.unwrap();
                let t0 = Instant::now();
                let req = Request::get(url).body(Full::new(Bytes::new())).unwrap();
                let resp = sender.send_request(req).await.unwrap();
                let _ = resp.into_body().collect().await.unwrap();
                latencies.push(t0.elapsed().as_micros());
            }
            latencies
        }

        // 1. Direct upstream baseline (no proxy)
        {
            let stream = TcpStream::connect(up_addr).await.unwrap();
            let _ = stream.set_nodelay(true);
            let (mut sender, conn) =
                hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                    .await
                    .unwrap();
            tokio::spawn(async move {
                let _ = conn.await;
            });
            for _ in 0..5 {
                sender.ready().await.unwrap();
                let req = Request::get("/fast").body(Full::new(Bytes::new())).unwrap();
                let resp = sender.send_request(req).await.unwrap();
                let _ = resp.into_body().collect().await.unwrap();
            }
            let mut direct = Vec::with_capacity(200);
            for _ in 0..200 {
                sender.ready().await.unwrap();
                let t0 = Instant::now();
                let req = Request::get("/fast").body(Full::new(Bytes::new())).unwrap();
                let resp = sender.send_request(req).await.unwrap();
                let _ = resp.into_body().collect().await.unwrap();
                direct.push(t0.elapsed().as_micros());
            }
            println!(
                "[e2e] direct_http1 (200 reqs): p50={:.0}us p95={:.0}us p99={:.0}us",
                percentile_us(&mut direct, 0.50),
                percentile_us(&mut direct, 0.95),
                percentile_us(&mut direct, 0.99),
            );
        }

        // 2. Proxy zero-rule HTTP/1.1 keep-alive
        {
            let mut lats = run_keepalive_http1(&proxy_addr, &fast_url, 200).await;
            println!(
                "[e2e] proxy_http1_zero_rule (200 reqs): p50={:.0}us p95={:.0}us p99={:.0}us",
                percentile_us(&mut lats, 0.50),
                percentile_us(&mut lats, 0.95),
                percentile_us(&mut lats, 0.99),
            );
        }

        // 3. Proxy matched host:// rule HTTP/1.1 keep-alive
        {
            let raw = format!("bench.local host://{up_addr}");
            let rules = parse_rules(&raw).unwrap();
            app_state.rule_engine.upsert_group(RuleGroup {
                id: "host-bench".into(),
                name: "host-bench".into(),
                folder: None,
                enabled: true,
                priority: 0,
                rules,
                raw_content: raw,
                created_at: 0,
                updated_at: 0,
                inline_values: HashMap::new(),
            });
            let mut lats =
                run_keepalive_http1(&proxy_addr, "http://bench.local/fast", 200).await;
            println!(
                "[e2e] proxy_http1_host_rule (200 reqs): p50={:.0}us p95={:.0}us p99={:.0}us",
                percentile_us(&mut lats, 0.50),
                percentile_us(&mut lats, 0.95),
                percentile_us(&mut lats, 0.99),
            );
            app_state.rule_engine.remove_group("host-bench");
        }

        // 4. Slow-trickle binary TTFB under domain-wide debug:// rule
        {
            let raw = "127.0.0.1 debug://".to_string();
            let rules = parse_rules(&raw).unwrap();
            app_state.rule_engine.upsert_group(RuleGroup {
                id: "debug-bench".into(),
                name: "debug-bench".into(),
                folder: None,
                enabled: true,
                priority: 0,
                rules,
                raw_content: raw,
                created_at: 0,
                updated_at: 0,
                inline_values: HashMap::new(),
            });
            let stream = TcpStream::connect(&proxy_addr).await.unwrap();
            let _ = stream.set_nodelay(true);
            let (mut sender, conn) =
                hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                    .await
                    .unwrap();
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let mut ttfb_us = Vec::with_capacity(5);
            for _ in 0..5 {
                sender.ready().await.unwrap();
                let t0 = Instant::now();
                let req = Request::get(&trickle_url)
                    .body(Full::new(Bytes::new()))
                    .unwrap();
                let mut resp = sender.send_request(req).await.unwrap();
                // Wait for response headers + first body chunk
                let _first = resp.body_mut().frame().await;
                ttfb_us.push(t0.elapsed().as_micros());
                let _ = resp.into_body().collect().await.unwrap();
            }
            println!(
                "[e2e] binary_ttfb_under_debug_rule (5 reqs): p50={:.1}ms p99={:.1}ms",
                percentile_us(&mut ttfb_us, 0.50) / 1000.0,
                percentile_us(&mut ttfb_us, 0.99) / 1000.0,
            );
            app_state.rule_engine.remove_group("debug-bench");
        }

        // 5. Capture index contention (8 concurrent proxy workers + concurrent search queries)
        {
            // Seed capture_index with 5,000 entries
            for i in 0..5_000usize {
                app_state.capture_index.record(crate::state::CapturedRequestData {
                    id: format!("seed-{i}"),
                    timestamp: i as i64,
                    method: "GET".into(),
                    url: format!("https://seed.example.com/item/{i}"),
                    host: "seed.example.com".into(),
                    path: format!("/item/{i}"),
                    protocol: "h2".into(),
                    ..Default::default()
                });
            }
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_q = Arc::clone(&stop);
            let state_q = Arc::clone(&app_state);
            let querier = tokio::spawn(async move {
                let mut queries = 0usize;
                while !stop_q.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = state_q.capture_index.matching(&CaptureIndexQuery {
                        search: Some("nonexistent".into()),
                        ..Default::default()
                    });
                    queries += 1;
                    tokio::task::yield_now().await;
                }
                queries
            });

            let mut workers = Vec::new();
            for _ in 0..8 {
                let pa = proxy_addr.clone();
                let fu = fast_url.clone();
                workers.push(tokio::spawn(async move {
                    run_keepalive_http1(&pa, &fu, 50).await
                }));
            }
            let mut all_lats = Vec::with_capacity(400);
            for w in workers {
                all_lats.extend(w.await.unwrap());
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let queries = querier.await.unwrap();
            println!(
                "[e2e] proxy_under_capture_query_contention (400 reqs, {queries} searches): p50={:.0}us p95={:.0}us p99={:.0}us",
                percentile_us(&mut all_lats, 0.50),
                percentile_us(&mut all_lats, 0.95),
                percentile_us(&mut all_lats, 0.99),
            );
        }

        proxy.stop().await.unwrap();
        upstream_task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn e2e_deferred_buffering_passthrough_and_timing() {
        use crate::state::AppState;
        use http_body_util::{BodyExt, Full, StreamBody};
        use hyper::body::Frame;
        use hyper::server::conn::http1 as server_http1;
        use hyper::service::service_fn;
        use hyper::{Request, Response};
        use hyper_util::rt::TokioIo;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};

        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        // Upstream HTTP server serving:
        // - /trickle.bin: 1 KiB immediately + 80ms sleep + 4 KiB (application/octet-stream)
        // - /page.html: <html><body>hello</body></html> (text/html)
        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = up_listener.accept().await else {
                    break;
                };
                let _ = stream.set_nodelay(true);
                tokio::spawn(async move {
                    let svc = service_fn(move |req: Request<hyper::body::Incoming>| async move {
                        if req.uri().path() == "/trickle.bin" {
                            let (tx, rx) = tokio::sync::mpsc::channel::<
                                std::result::Result<Frame<Bytes>, std::convert::Infallible>,
                            >(4);
                            tokio::spawn(async move {
                                let _ = tx.send(Ok(Frame::data(Bytes::from(vec![b'x'; 512])))).await;
                                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                                let _ = tx.send(Ok(Frame::data(Bytes::from(vec![b'y'; 512])))).await;
                            });
                            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                                rx.recv().await.map(|item| (item, rx))
                            });
                            return Ok::<_, std::convert::Infallible>(
                                Response::builder()
                                    .status(200)
                                    .header("content-type", "application/octet-stream")
                                    .body(StreamBody::new(stream).boxed())
                                    .unwrap(),
                            );
                        }
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(200)
                                .header("content-type", "text/html; charset=utf-8")
                                .body(
                                    Full::new(Bytes::from_static(
                                        b"<html><head></head><body>hello</body></html>",
                                    ))
                                    .boxed(),
                                )
                                .unwrap(),
                        )
                    });
                    let _ = server_http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                });
            }
        });

        // Raw TCP echo server for `disable://intercept` TLS/TCP passthrough verification
        let raw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let raw_addr = raw_listener.local_addr().unwrap();
        let raw_task = tokio::spawn(async move {
            if let Ok((mut s, _)) = raw_listener.accept().await {
                let mut buf = [0u8; 16];
                if let Ok(n) = s.read(&mut buf).await {
                    let _ = s.write_all(&buf[..n]).await;
                }
            }
        });

        let temp_dir = tempfile::tempdir().unwrap();
        let app_state = Arc::new(AppState::new_headless(temp_dir.path().to_path_buf()).unwrap());
        let ca = app_state.get_or_init_ca().unwrap();
        let proxy_port = pick_free_port().await;
        let mut proxy = ProxyServer::new(
            ProxyConfig {
                port: proxy_port,
                ..ProxyConfig::default()
            },
            ca,
            app_state.rule_engine.clone(),
            app_state.body_storage.clone(),
            Arc::clone(&app_state),
        );
        proxy.start().await.unwrap();

        // Install domain-wide `debug://` rule on 127.0.0.1 + `disable://intercept` on raw_addr port
        let raw_rules = format!(
            "127.0.0.1:{up_port} debug://\n127.0.0.1:{raw_port} disable://intercept\n",
            up_port = up_addr.port(),
            raw_port = raw_addr.port(),
        );
        let rules = parse_rules(&raw_rules).unwrap();
        app_state.rule_engine.upsert_group(RuleGroup {
            id: "e2e-test".into(),
            name: "e2e-test".into(),
            folder: None,
            enabled: true,
            priority: 0,
            rules,
            raw_content: raw_rules,
            created_at: 0,
            updated_at: 0,
            inline_values: HashMap::new(),
        });

        // 1. Binary trickle under `debug://` must stream first byte in < 80ms (not 120ms!)
        let stream = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
            .await
            .unwrap();
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });

        sender.ready().await.unwrap();
        let t0 = Instant::now();
        let req = Request::get(format!("http://{up_addr}/trickle.bin"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let mut resp = sender.send_request(req).await.unwrap();
        let first_frame = resp.body_mut().frame().await.unwrap().unwrap();
        let ttfb = t0.elapsed();
        assert_eq!(first_frame.into_data().unwrap().len(), 512);
        assert!(
            ttfb.as_millis() < 80,
            "Binary response under debug:// should stream immediately without buffering, got {:?}",
            ttfb
        );
        let rest = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(rest.len(), 512);

        // 2. HTML page under same `debug://` rule MUST still receive injected debug script!
        sender.ready().await.unwrap();
        let req = Request::get(format!("http://{up_addr}/page.html"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        let html = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec())
            .unwrap();
        assert!(
            html.contains("__postgate") || html.contains("postgate"),
            "HTML under debug:// must receive injected script"
        );

        // Wait briefly for async capture worker to record completed entries with real timing
        let mut has_timing = false;
        for _ in 0..25 {
            let captured = app_state
                .capture_index
                .matching(&crate::capture_index::CaptureIndexQuery::default());
            if captured.iter().any(|c| c.timing.is_some()) {
                has_timing = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            has_timing,
            "Completed captures must include real per-phase RequestTiming"
        );

        // 3. `disable://intercept` CONNECT must splice raw TCP bytes without MITM TLS
        let mut raw_client = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
            .await
            .unwrap();
        let connect_req = format!(
            "CONNECT 127.0.0.1:{p} HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n",
            p = raw_addr.port()
        );
        raw_client.write_all(connect_req.as_bytes()).await.unwrap();
        let mut head = [0u8; 128];
        let n = raw_client.read(&mut head).await.unwrap();
        let head_str = String::from_utf8_lossy(&head[..n]);
        assert!(head_str.contains("200"), "Expected 200 CONNECT, got {head_str}");
        raw_client.write_all(b"RAW-ECHO").await.unwrap();
        let mut echoed = [0u8; 8];
        raw_client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"RAW-ECHO");

        proxy.stop().await.unwrap();
        upstream_task.abort();
        raw_task.abort();
    }
}
