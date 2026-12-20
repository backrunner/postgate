//! Remote rule resource fetch/cache with parallel + single-flight coalescing.
//!
//! Whistle allows `file://`, `resBody://`, and `mock://` to point at
//! `http(s)` resources. The rule applicator stays synchronous; proxy code
//! fetches those resources ahead of rule application and passes the bytes in
//! via `ResolveCtx`.

use crate::proxy::body::{
    collect_body_limited, decompress_body_bounded, MAX_BODY_SIZE, MAX_DECOMPRESSED_BODY_SIZE,
};
use crate::proxy::upstream::SharedClient;
use crate::rules::{ResolvedResource, ResolvedResources};
use bytes::Bytes;
use dashmap::DashMap;
use futures_util::future::join_all;
use http_body_util::{BodyExt, Full};
use hyper::header::{CONTENT_ENCODING, CONTENT_TYPE, LOCATION};
use hyper::{Method, Request};
use moka::sync::Cache;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

const REMOTE_RESOURCE_TTL: Duration = Duration::from_secs(30);
const REMOTE_RESOURCE_TIMEOUT: Duration = Duration::from_secs(10);
const REMOTE_RESOURCE_CACHE_CAPACITY: u64 = 128;

#[derive(Clone)]
pub struct RemoteResourceCache {
    cache: Cache<String, ResolvedResource>,
    in_flight: Arc<DashMap<String, Arc<Notify>>>,
}

impl RemoteResourceCache {
    pub fn new() -> Self {
        Self {
            cache: Cache::builder()
                .max_capacity(REMOTE_RESOURCE_CACHE_CAPACITY)
                .time_to_live(REMOTE_RESOURCE_TTL)
                .build(),
            in_flight: Arc::new(DashMap::new()),
        }
    }

    pub async fn fetch_all(&self, client: &SharedClient, urls: &[String]) -> ResolvedResources {
        if urls.is_empty() {
            return ResolvedResources::new();
        }

        // Single-URL fast path avoids allocating a Futures Vec.
        if urls.len() == 1 {
            let mut resolved = ResolvedResources::with_capacity(1);
            if let Some(res) = self.fetch_cached_single_flight(client, &urls[0]).await {
                resolved.insert(urls[0].clone(), res);
            }
            return resolved;
        }

        let results = join_all(
            urls.iter()
                .map(|url| async move { (url.clone(), self.fetch_cached_single_flight(client, url).await) }),
        )
        .await;

        let mut resolved = ResolvedResources::with_capacity(results.len());
        for (url, maybe_res) in results {
            if let Some(res) = maybe_res {
                resolved.insert(url, res);
            }
        }
        resolved
    }

    async fn fetch_cached_single_flight(
        &self,
        client: &SharedClient,
        url: &str,
    ) -> Option<ResolvedResource> {
        if let Some(resource) = self.cache.get(url) {
            return Some(resource);
        }

        let (notify, is_leader) = {
            use dashmap::mapref::entry::Entry;
            match self.in_flight.entry(url.to_string()) {
                Entry::Occupied(existing) => (Arc::clone(existing.get()), false),
                Entry::Vacant(vacant) => {
                    let n = Arc::new(Notify::new());
                    vacant.insert(Arc::clone(&n));
                    (n, true)
                }
            }
        };

        if !is_leader {
            let notified = notify.notified();
            if let Some(resource) = self.cache.get(url) {
                return Some(resource);
            }
            let _ = tokio::time::timeout(REMOTE_RESOURCE_TIMEOUT, notified).await;
            return self.cache.get(url);
        }

        struct Guard {
            map: Arc<DashMap<String, Arc<Notify>>>,
            key: String,
            notify: Arc<Notify>,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                self.map.remove(&self.key);
                self.notify.notify_waiters();
            }
        }
        let _guard = Guard {
            map: Arc::clone(&self.in_flight),
            key: url.to_string(),
            notify,
        };

        match self.fetch_one(client, url).await {
            Ok(resource) => {
                self.cache.insert(url.to_string(), resource.clone());
                Some(resource)
            }
            Err(e) => {
                tracing::warn!("Failed to fetch remote rule resource {}: {}", url, e);
                None
            }
        }
    }

    async fn fetch_one(
        &self,
        client: &SharedClient,
        url: &str,
    ) -> crate::error::Result<ResolvedResource> {
        const MAX_REDIRECTS: usize = 5;
        let mut current_url = url.to_string();

        let response = {
            let mut redirects = 0usize;
            loop {
                let request = Request::builder()
                    .method(Method::GET)
                    .uri(&current_url)
                    .body(Full::new(Bytes::new()).map_err(|_| unreachable!()).boxed())
                    .map_err(|e| {
                        crate::error::PostGateError::Proxy(format!(
                            "Failed to build remote resource request: {}",
                            e
                        ))
                    })?;

                let resp =
                    match tokio::time::timeout(REMOTE_RESOURCE_TIMEOUT, client.request(request))
                        .await
                    {
                        Ok(result) => result.map_err(|e| {
                            crate::error::PostGateError::Proxy(format!(
                                "Remote resource request failed: {}",
                                e
                            ))
                        })?,
                        Err(_) => {
                            return Err(crate::error::PostGateError::Proxy(format!(
                                "Remote resource request timed out after {} ms",
                                REMOTE_RESOURCE_TIMEOUT.as_millis()
                            )));
                        }
                    };

                let status = resp.status();
                if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                    if redirects >= MAX_REDIRECTS {
                        return Err(crate::error::PostGateError::Proxy(format!(
                            "Remote resource {} exceeded {} redirects",
                            url, MAX_REDIRECTS
                        )));
                    }
                    let loc = resp
                        .headers()
                        .get(LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| {
                            crate::error::PostGateError::Proxy(format!(
                                "Remote resource {} returned {} without Location header",
                                current_url, status
                            ))
                        })?;
                    let next_url = url::Url::parse(&current_url)
                        .and_then(|base| base.join(loc))
                        .map_err(|e| {
                            crate::error::PostGateError::Proxy(format!(
                                "Invalid redirect Location '{}' from {}: {}",
                                loc, current_url, e
                            ))
                        })?;
                    if !matches!(next_url.scheme(), "http" | "https") {
                        return Err(crate::error::PostGateError::Proxy(format!(
                            "Unsupported redirect scheme in '{}'",
                            next_url
                        )));
                    }
                    current_url = next_url.to_string();
                    redirects += 1;
                    continue;
                }

                if !status.is_success() {
                    return Err(crate::error::PostGateError::Proxy(format!(
                        "Remote resource {} returned HTTP {}",
                        current_url, status
                    )));
                }

                break resp;
            }
        };

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let content_encoding = response
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);

        let captured = match tokio::time::timeout(
            REMOTE_RESOURCE_TIMEOUT,
            collect_body_limited(response.into_body(), MAX_BODY_SIZE),
        )
        .await
        {
            Ok(result) => result.map_err(|e| {
                crate::error::PostGateError::Proxy(format!(
                    "Failed to read remote resource response: {}",
                    e
                ))
            })?,
            Err(_) => {
                return Err(crate::error::PostGateError::Proxy(format!(
                    "Remote resource body timed out after {} ms",
                    REMOTE_RESOURCE_TIMEOUT.as_millis()
                )));
            }
        };

        if captured.truncated {
            tracing::warn!(
                "Remote rule resource {} exceeded {} bytes; using truncated body",
                url,
                MAX_BODY_SIZE
            );
        }

        let body = decompress_body_bounded(
            &captured.data,
            content_encoding.as_deref(),
            MAX_DECOMPRESSED_BODY_SIZE,
        )
        .unwrap_or(captured.data);

        Ok(ResolvedResource { body, content_type })
    }
}

impl Default for RemoteResourceCache {
    fn default() -> Self {
        Self::new()
    }
}
