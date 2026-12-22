use crate::state::CapturedRequestData;
use dashmap::DashMap;
use parking_lot::RwLock;
use std::collections::VecDeque;
use std::sync::Arc;

pub const DEFAULT_CAPTURE_INDEX_LIMIT: usize = 10_000;

#[derive(Debug, Clone, Default)]
pub struct CaptureIndexQuery {
    pub search: Option<String>,
    pub methods: Vec<String>,
    pub hosts: Vec<String>,
    pub protocols: Vec<String>,
    pub status_codes: Vec<u16>,
    pub content_types: Vec<String>,
    pub has_rules: Option<bool>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct CaptureIndexPage {
    pub items: Vec<CapturedRequestData>,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
}

pub struct CaptureIndex {
    /// Ordered newest-first list of request IDs. Uses `RwLock` + `Arc<str>` so
    /// concurrent searches only take a shared read lock and clone refcounts
    /// instead of blocking proxy writes while deep-cloning 10,000 `String`s.
    order: RwLock<VecDeque<Arc<str>>>,
    entries: DashMap<String, CapturedRequestData>,
    max_entries: usize,
}

impl CaptureIndex {
    pub fn new(max_entries: usize) -> Self {
        Self {
            order: RwLock::new(VecDeque::new()),
            entries: DashMap::new(),
            max_entries,
        }
    }

    pub fn record(&self, mut data: CapturedRequestData) {
        // Fast path for existing entries (`Completed` / `Error` updates):
        // update the DashMap shard directly WITHOUT acquiring `self.order` at all!
        if let Some(mut existing) = self.entries.get_mut(&data.id) {
            coalesce_capture_fields(&mut data, existing.value());
            *existing.value_mut() = data;
            return;
        }

        let id = data.id.clone();
        let mut evicted: Vec<CapturedRequestData> = Vec::new();
        {
            // Acquire `order` write lock before inserting new IDs so `record()`
            // and `clear()` maintain consistent lock ordering without orphaned keys.
            let mut order = self.order.write();
            match self.entries.entry(id.clone()) {
                dashmap::mapref::entry::Entry::Occupied(mut existing) => {
                    coalesce_capture_fields(&mut data, existing.get());
                    existing.insert(data);
                }
                dashmap::mapref::entry::Entry::Vacant(vacant) => {
                    vacant.insert(data);
                    order.push_front(Arc::<str>::from(id));
                    while order.len() > self.max_entries {
                        if let Some(removed) = order.pop_back() {
                            if let Some((_, val)) = self.entries.remove(removed.as_ref()) {
                                evicted.push(val);
                            }
                        }
                    }
                }
            }
        }
        // Drop evicted entries outside the `order` write lock.
        drop(evicted);
    }

    pub fn get(&self, id: &str) -> Option<CapturedRequestData> {
        self.entries.get(id).map(|entry| entry.clone())
    }

    pub fn clear(&self) {
        let mut order = self.order.write();
        self.entries.clear();
        order.clear();
    }

    /// Remove every entry older than `timestamp` and return the removed IDs.
    pub fn remove_before(&self, timestamp: i64) -> Vec<String> {
        let mut removed = Vec::new();
        let mut order = self.order.write();
        order.retain(|id| {
            let older = self
                .entries
                .remove_if(id.as_ref(), |_, data| data.timestamp < timestamp)
                .is_some();
            if older {
                removed.push(id.to_string());
            }
            !older
        });
        removed
    }

    pub fn search(&self, mut query: CaptureIndexQuery) -> CaptureIndexPage {
        if query.limit == 0 {
            query.limit = 50;
        }
        query.limit = query.limit.min(500);

        let matches = self.matching(&query);

        let total = matches.len();
        let items = matches
            .into_iter()
            .skip(query.offset)
            .take(query.limit)
            .collect::<Vec<_>>();
        let has_more = query.offset + items.len() < total;

        CaptureIndexPage {
            items,
            total,
            offset: query.offset,
            limit: query.limit,
            has_more,
        }
    }

    pub fn matching(&self, query: &CaptureIndexQuery) -> Vec<CapturedRequestData> {
        let ids: Vec<Arc<str>> = {
            let order = self.order.read();
            order.iter().cloned().collect()
        };
        ids.iter()
            .filter_map(|id| self.entries.get(id.as_ref()).map(|entry| entry.clone()))
            .filter(|data| capture_matches(data, query))
            .collect()
    }
}

#[inline]
fn coalesce_capture_fields(data: &mut CapturedRequestData, prev: &CapturedRequestData) {
    if data.remote_addr.is_none() {
        data.remote_addr = prev.remote_addr.clone();
    }
    if data.request_headers.is_none() {
        data.request_headers = prev.request_headers.clone();
    }
    if data.content_type.is_none() {
        data.content_type = prev.content_type.clone();
    }
    if data.tls_version.is_none() {
        data.tls_version = prev.tls_version.clone();
    }
    if data.request_size == 0 && prev.request_size > 0 {
        data.request_size = prev.request_size;
    }
    if data.timing.is_none() {
        data.timing = prev.timing.clone();
    }
}

impl Default for CaptureIndex {
    fn default() -> Self {
        Self::new(DEFAULT_CAPTURE_INDEX_LIMIT)
    }
}

pub(crate) fn capture_matches(data: &CapturedRequestData, query: &CaptureIndexQuery) -> bool {
    if let Some(since) = query.since {
        if data.timestamp < since {
            return false;
        }
    }
    if let Some(until) = query.until {
        if data.timestamp > until {
            return false;
        }
    }

    if !query.methods.is_empty()
        && !query
            .methods
            .iter()
            .any(|method| method.eq_ignore_ascii_case(&data.method))
    {
        return false;
    }

    if !query.hosts.is_empty()
        && !query
            .hosts
            .iter()
            .any(|host| data.host.eq_ignore_ascii_case(host) || data.host.contains(host))
    {
        return false;
    }

    if !query.protocols.is_empty()
        && !query
            .protocols
            .iter()
            .any(|protocol| data.protocol.eq_ignore_ascii_case(protocol))
    {
        return false;
    }

    if !query.status_codes.is_empty() {
        match data.response_status {
            Some(status) if query.status_codes.contains(&status) => {}
            _ => return false,
        }
    }

    if !query.content_types.is_empty() {
        let content_type = data.content_type.as_deref().unwrap_or_default();
        if !query.content_types.iter().any(|expected| {
            content_type
                .to_lowercase()
                .contains(&expected.to_lowercase())
        }) {
            return false;
        }
    }

    if let Some(has_rules) = query.has_rules {
        if data.matched_rules.is_empty() == has_rules {
            return false;
        }
    }

    if let Some(search) = &query.search {
        let needle = search.to_lowercase();
        if !data.url.to_lowercase().contains(&needle)
            && !data.host.to_lowercase().contains(&needle)
            && !data.path.to_lowercase().contains(&needle)
            && !data.method.to_lowercase().contains(&needle)
        {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_before_drops_only_older_entries() {
        let index = CaptureIndex::new(8);
        for (id, timestamp) in [("old", 1), ("edge", 5), ("new", 9)] {
            index.record(CapturedRequestData {
                id: id.into(),
                timestamp,
                ..Default::default()
            });
        }
        assert_eq!(index.remove_before(5), vec!["old".to_string()]);
        assert!(index.get("old").is_none());
        let page = index.search(CaptureIndexQuery::default());
        assert_eq!(page.total, 2);
    }

    #[test]
    fn record_coalesces_started_fields_on_completed_update() {
        let index = CaptureIndex::new(8);
        index.record(CapturedRequestData {
            id: "req-1".into(),
            method: "GET".into(),
            url: "https://example.com/a".into(),
            host: "example.com".into(),
            path: "/a".into(),
            remote_addr: Some("127.0.0.1:54321".into()),
            tls_version: Some("TLS 1.3".into()),
            content_type: Some("application/json".into()),
            request_size: 42,
            ..Default::default()
        });

        // Completed event omitting remote_addr / request_size must preserve Started metadata.
        index.record(CapturedRequestData {
            id: "req-1".into(),
            method: "GET".into(),
            url: "https://example.com/a".into(),
            host: "example.com".into(),
            path: "/a".into(),
            response_status: Some(200),
            response_size: Some(0),
            ..Default::default()
        });

        let entry = index.get("req-1").unwrap();
        assert_eq!(entry.response_status, Some(200));
        assert_eq!(entry.response_size, Some(0));
        assert_eq!(entry.request_size, 42);
        assert_eq!(entry.remote_addr.as_deref(), Some("127.0.0.1:54321"));
        assert_eq!(entry.tls_version.as_deref(), Some("TLS 1.3"));
        assert_eq!(entry.content_type.as_deref(), Some("application/json"));
    }
}
