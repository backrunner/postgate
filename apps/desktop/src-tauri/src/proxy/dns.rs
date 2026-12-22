//! Single-flight TTL DNS cache + Happy Eyeballs helper for ultra-low latency
//! upstream connections.
//!
//! `hyper_util::client::legacy::connect::HttpConnector` defaults to
//! `GaiResolver`, which calls `tokio::task::spawn_blocking(getaddrinfo)` on
//! every single new TCP connection with zero caching and zero coalescing.
//!
//! [`CachingDnsResolver`] wraps `tokio::net::lookup_host` with:
//! 1. **Instant zero-syscall bypass** for IPv4/IPv6 literals and `localhost`.
//! 2. **Bounded TTL cache** (`moka`, 4096 hosts, 60s TTL) for fast warm hits.
//! 3. **Single-flight deduplication** (`DashMap<String, Arc<Notify>>`) so 50
//!    simultaneous cold streams to the same host issue only **one** OS DNS
//!    lookup instead of 50 blocking `getaddrinfo` threads.
//! 4. **Speculative `prefetch()`** triggered on HTTP `CONNECT` so upstream DNS
//!    completes while the client is still performing its local TLS handshake.

use dashmap::DashMap;
use hyper_util::client::legacy::connect::dns::Name;
use moka::sync::Cache;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::Notify;
use tower_service::Service;

const DNS_CACHE_MAX_CAPACITY: u64 = 4096;
const DNS_CACHE_TTL: Duration = Duration::from_secs(60);

tokio::task_local! {
    /// Task-scoped `/etc/hosts`-style override, used when a `host://` rule sends
    /// an HTTPS/WSS domain to another server so TLS SNI, certificate
    /// verification, and `:authority` stay on the domain.
    pub static DNS_HOST_OVERRIDE: HostOverride;
}

/// Connect to `target` (an IP address or another hostname) for `host`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostOverride {
    pub host: String,
    pub target: String,
}

impl HostOverride {
    fn target_for(&self, host: &str) -> Option<String> {
        strip_ipv6_brackets(&self.host)
            .eq_ignore_ascii_case(strip_ipv6_brackets(host))
            .then(|| self.target.clone())
    }

    /// Whether connections end up on this machine.
    pub fn is_loopback(&self) -> bool {
        is_loopback_host(&self.target)
    }
}

/// `localhost`, `*.localhost`, `127.0.0.0/8` and `::1`.
pub fn is_loopback_host(host: &str) -> bool {
    let bare = strip_ipv6_brackets(host).trim_end_matches('.');
    match bare.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => {
            let bare = bare.to_ascii_lowercase();
            bare == "localhost" || bare.ends_with(".localhost")
        }
    }
}

/// Resolved IP address list shared across cache hits.
type CachedIps = Arc<Vec<IpAddr>>;

#[derive(Clone)]
pub struct CachingDnsResolver {
    cache: Cache<String, CachedIps>,
    in_flight: Arc<DashMap<String, Arc<Notify>>>,
    /// Override that applies to every lookup made through this handle.
    host_override: Option<Arc<HostOverride>>,
}

impl Default for CachingDnsResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl CachingDnsResolver {
    pub fn new() -> Self {
        Self {
            cache: Cache::builder()
                .max_capacity(DNS_CACHE_MAX_CAPACITY)
                .time_to_live(DNS_CACHE_TTL)
                .build(),
            in_flight: Arc::new(DashMap::new()),
            host_override: None,
        }
    }

    /// A resolver sharing this cache that always applies `host_override`.
    pub fn with_host_override(&self, host_override: HostOverride) -> Self {
        Self {
            host_override: Some(Arc::new(host_override)),
            ..self.clone()
        }
    }

    fn override_for(&self, host: &str) -> Option<String> {
        if let Some(fixed) = &self.host_override {
            return fixed.target_for(host);
        }
        DNS_HOST_OVERRIDE
            .try_with(|ov| ov.target_for(host))
            .ok()
            .flatten()
    }

    /// Clear all cached DNS entries (e.g. when network changes or requested by user/agent).
    pub fn clear(&self) {
        self.cache.invalidate_all();
    }

    /// Return current number of cached hostnames.
    pub fn entry_count(&self) -> u64 {
        self.cache.entry_count()
    }

    /// Fire-and-forget speculative DNS warm-up for a hostname (used on `CONNECT`).
    pub fn prefetch(&self, host: &str) {
        let bare = strip_ipv6_brackets(host);
        if bare.is_empty()
            || bare.eq_ignore_ascii_case("localhost")
            || bare.parse::<IpAddr>().is_ok()
        {
            return;
        }
        let key = normalize_host_key(bare);
        if self.cache.contains_key(&key) || self.in_flight.contains_key(&key) {
            return;
        }
        let resolver = self.clone();
        tokio::spawn(async move {
            let _ = resolver.resolve_ips(&key).await;
        });
    }

    /// Resolve a hostname into a list of `IpAddr`s with caching + single-flight coalescing.
    pub async fn resolve_ips(&self, host: &str) -> io::Result<CachedIps> {
        let overridden = self.override_for(host);
        let bare = strip_ipv6_brackets(overridden.as_deref().unwrap_or(host));

        // Fast zero-syscall bypass for IP literals.
        if let Ok(ip) = bare.parse::<IpAddr>() {
            return Ok(Arc::new(vec![ip]));
        }

        // Fast loopback bypass for `localhost` (prefer IPv4 first so local dev servers
        // bound only to 127.0.0.1 connect immediately without IPv6 ECONNREFUSED).
        if is_loopback_host(bare) {
            return Ok(Arc::new(vec![
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(Ipv6Addr::LOCALHOST),
            ]));
        }

        let key = normalize_host_key(bare);

        // 1. Fast cache hit
        if let Some(ips) = self.cache.get(&key) {
            return Ok(ips);
        }

        // 2. Single-flight leader / follower election
        let (notify, is_leader) = {
            use dashmap::mapref::entry::Entry;
            match self.in_flight.entry(key.clone()) {
                Entry::Occupied(existing) => (Arc::clone(existing.get()), false),
                Entry::Vacant(vacant) => {
                    let n = Arc::new(Notify::new());
                    vacant.insert(Arc::clone(&n));
                    (n, true)
                }
            }
        };

        if !is_leader {
            // Wait for leader to populate the cache (or fail)
            let notified = notify.notified();
            // Re-check cache in case leader finished between entry() and notified()
            if let Some(ips) = self.cache.get(&key) {
                return Ok(ips);
            }
            notified.await;
            if let Some(ips) = self.cache.get(&key) {
                return Ok(ips);
            }
            // Leader failed — fall back to a direct OS lookup
            return self.lookup_os(&key).await;
        }

        // Leader executes the single OS lookup; RAII guard ensures waiters are
        // ALWAYS woken even on cancellation/panic.
        struct InFlightGuard {
            map: Arc<DashMap<String, Arc<Notify>>>,
            key: String,
            notify: Arc<Notify>,
        }
        impl Drop for InFlightGuard {
            fn drop(&mut self) {
                self.map.remove(&self.key);
                self.notify.notify_waiters();
            }
        }
        let _guard = InFlightGuard {
            map: Arc::clone(&self.in_flight),
            key: key.clone(),
            notify,
        };

        let ips = self.lookup_os(&key).await?;
        self.cache.insert(key, Arc::clone(&ips));
        Ok(ips)
    }

    async fn lookup_os(&self, host: &str) -> io::Result<CachedIps> {
        let mut addrs: Vec<IpAddr> = tokio::net::lookup_host((host, 0))
            .await?
            .map(|sa| sa.ip())
            .collect();

        // Deduplicate while preserving OS order (RFC 6724)
        let mut deduped = Vec::with_capacity(addrs.len());
        for ip in addrs.drain(..) {
            if !deduped.contains(&ip) {
                deduped.push(ip);
            }
        }

        if deduped.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("DNS lookup returned no addresses for '{host}'"),
            ));
        }

        Ok(Arc::new(deduped))
    }

    /// Connect a TCP stream to `host:port` using cached DNS + fast Happy Eyeballs
    /// (35ms stagger between IPv6 and IPv4 candidates) + `TCP_NODELAY`.
    pub async fn connect_tcp(
        &self,
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> io::Result<tokio::net::TcpStream> {
        let ips = self.resolve_ips(host).await?;
        let addrs: Vec<SocketAddr> = ips.iter().map(|&ip| SocketAddr::new(ip, port)).collect();

        let stream = tokio::time::timeout(timeout, happy_eyeballs_connect(&addrs))
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("TCP connect to {host}:{port} timed out"),
                )
            })??;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }
}

/// Minimal RFC 8305 Happy Eyeballs TCP connect across interleaved IPv6/IPv4
/// candidate addresses with a tight 35ms head-start stagger.
async fn happy_eyeballs_connect(addrs: &[SocketAddr]) -> io::Result<tokio::net::TcpStream> {
    if addrs.len() == 1 {
        return tokio::net::TcpStream::connect(addrs[0]).await;
    }

    // Interleave families so IPv4 and IPv6 race rather than trying 4 dead IPv6 addresses first.
    let v6: Vec<SocketAddr> = addrs.iter().copied().filter(|a| a.is_ipv6()).collect();
    let v4: Vec<SocketAddr> = addrs.iter().copied().filter(|a| a.is_ipv4()).collect();
    let mut ordered = Vec::with_capacity(addrs.len());
    let first_is_v6 = addrs.first().is_some_and(|a| a.is_ipv6());
    let max_len = v6.len().max(v4.len());
    for i in 0..max_len {
        if first_is_v6 {
            if let Some(&a) = v6.get(i) {
                ordered.push(a);
            }
            if let Some(&a) = v4.get(i) {
                ordered.push(a);
            }
        } else {
            if let Some(&a) = v4.get(i) {
                ordered.push(a);
            }
            if let Some(&a) = v6.get(i) {
                ordered.push(a);
            }
        }
    }

    use tokio::task::JoinSet;
    const STAGGER: Duration = Duration::from_millis(35);

    let mut set: JoinSet<io::Result<tokio::net::TcpStream>> = JoinSet::new();
    let mut next_idx = 0usize;
    let mut last_err: Option<io::Error> = None;

    // Launch first candidate immediately
    set.spawn(tokio::net::TcpStream::connect(ordered[next_idx]));
    next_idx += 1;

    while !set.is_empty() {
        if next_idx < ordered.len() {
            match tokio::time::timeout(STAGGER, set.join_next()).await {
                Ok(Some(Ok(Ok(stream)))) => {
                    set.abort_all();
                    return Ok(stream);
                }
                Ok(Some(Ok(Err(e)))) => {
                    last_err = Some(e);
                    // Failed fast — immediately launch next candidate without waiting STAGGER
                    set.spawn(tokio::net::TcpStream::connect(ordered[next_idx]));
                    next_idx += 1;
                }
                Ok(Some(Err(join_err))) => {
                    last_err = Some(io::Error::other(join_err.to_string()));
                    set.spawn(tokio::net::TcpStream::connect(ordered[next_idx]));
                    next_idx += 1;
                }
                Ok(None) => break,
                Err(_) => {
                    // STAGGER elapsed — race the next candidate concurrently
                    set.spawn(tokio::net::TcpStream::connect(ordered[next_idx]));
                    next_idx += 1;
                }
            }
        } else {
            match set.join_next().await {
                Some(Ok(Ok(stream))) => {
                    set.abort_all();
                    return Ok(stream);
                }
                Some(Ok(Err(e))) => last_err = Some(e),
                Some(Err(join_err)) => last_err = Some(io::Error::other(join_err.to_string())),
                None => break,
            }
        }
    }

    Err(last_err.unwrap_or_else(|| io::Error::other("All TCP connection attempts failed")))
}

fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}

fn normalize_host_key(host: &str) -> String {
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// Iterator yielded to `hyper_util::client::legacy::connect::HttpConnector`.
pub struct ResolvedAddrs {
    ips: CachedIps,
    index: usize,
}

impl Iterator for ResolvedAddrs {
    type Item = SocketAddr;

    fn next(&mut self) -> Option<Self::Item> {
        let ip = *self.ips.get(self.index)?;
        self.index += 1;
        Some(SocketAddr::new(ip, 0))
    }
}

impl Service<Name> for CachingDnsResolver {
    type Response = ResolvedAddrs;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, name: Name) -> Self::Future {
        let resolver = self.clone();
        let host = name.as_str().to_string();
        Box::pin(async move {
            let ips = resolver.resolve_ips(&host).await?;
            Ok(ResolvedAddrs { ips, index: 0 })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolves_ip_literals_and_localhost_without_network() {
        let resolver = CachingDnsResolver::new();

        let v4 = resolver.resolve_ips("127.0.0.1").await.unwrap();
        assert_eq!(v4.as_slice(), &[IpAddr::V4(Ipv4Addr::LOCALHOST)]);

        let v6 = resolver.resolve_ips("[::1]").await.unwrap();
        assert_eq!(v6.as_slice(), &[IpAddr::V6(Ipv6Addr::LOCALHOST)]);

        let local = resolver.resolve_ips("localhost").await.unwrap();
        assert_eq!(local[0], IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(local.contains(&IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert_eq!(resolver.entry_count(), 0);
    }
}
