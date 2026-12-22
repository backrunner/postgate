use super::types::{
    compile_whistle_wildcard, wildcard_remaining, CompiledUrlFilters, FilterContext, MatchTarget, Pattern,
    PatternMatchResult, Rule, RuleAction, RuleGroup,
};
use dashmap::DashMap;
use parking_lot::{Mutex, RwLock};
use regex::Regex;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Rule engine for matching and applying rules
pub struct RuleEngine {
    /// All rule groups, indexed by ID
    groups: DashMap<String, RuleGroup>,
    /// Cached compiled rules for fast matching
    compiled_rules: RwLock<CompiledRuleSet>,
    /// Lock-free fast-path indicator: when false, no enabled rules exist so
    /// `match_request_with_client_ip` returns immediately without acquiring
    /// the RwLock or allocating.
    has_active_rules: AtomicBool,
    /// Lock-free indicator of whether any stored rule group uses external `@`
    /// rule includes, avoiding 1s watcher group cloning when unused.
    has_external_includes: AtomicBool,
    /// Serializes `rebuild_cache` mutations so concurrent group edits / file
    /// watcher reloads can never overwrite `compiled_rules` with a stale
    /// snapshot or desynchronize `has_active_rules`. Never touched on request
    /// matching paths.
    rebuild_lock: Mutex<()>,
}

#[derive(Default)]
struct CompiledRuleSet {
    rules: Vec<CompiledRule>,
    host_index: HashMap<String, Vec<usize>>,
    fallback: Vec<usize>,
    has_debug_rules: bool,
}

/// A compiled rule optimized for fast matching (only enabled rules from enabled groups)
struct CompiledRule {
    rule: Arc<Rule>,
    /// Shared reference to the owning group's inline value definitions.
    /// `Arc` so cloning into a `MatchedRule` is cheap.
    inline_values: Arc<HashMap<String, String>>,
    /// Pre-compiled regex for multi-star `Pattern::Wildcard` (avoids global
    /// `WILDCARD_CACHE` lookups and `Regex::clone` on every request).
    wildcard_regex: Option<Regex>,
    /// Pre-compiled `includeFilter` / `excludeFilter` URL matchers (avoids
    /// global `FILTER_CACHE` lookups and `Regex::clone` on every request).
    compiled_url_filters: Option<CompiledUrlFilters>,
    /// Whether `matches_host` can ever succeed for this pattern (false for
    /// path-bearing URLs, scheme wildcards, PathPrefix, Port).
    can_match_host_fallback: bool,
    /// Whether this rule contains any response-stage actions (so response-capable
    /// `ct:` / `headers` filters must be deferred past request prefiltering).
    has_response_actions: bool,
}

/// Result of matching a rule, includes the rule and match details
#[derive(Debug, Clone)]
pub struct MatchedRule {
    pub rule: Arc<Rule>,
    /// The remaining path after the matched prefix (for whistle-compatible path forwarding)
    pub remaining_path: String,
    /// Inline `{name}` definitions from the matched rule's group, used by the
    /// applicator to resolve value references. An empty map if the group has
    /// no inline definitions.
    pub inline_values: Arc<HashMap<String, String>>,
}

impl RuleEngine {
    /// Create a new rule engine
    pub fn new() -> Self {
        Self {
            groups: DashMap::new(),
            compiled_rules: RwLock::new(CompiledRuleSet::default()),
            has_active_rules: AtomicBool::new(false),
            has_external_includes: AtomicBool::new(false),
            rebuild_lock: Mutex::new(()),
        }
    }

    /// Add or update a rule group
    pub fn upsert_group(&self, group: RuleGroup) {
        self.groups.insert(group.id.clone(), group);
        self.rebuild_cache();
    }

    /// Remove a rule group
    pub fn remove_group(&self, group_id: &str) -> Option<RuleGroup> {
        let removed = self.groups.remove(group_id).map(|(_, g)| g);
        if removed.is_some() {
            self.rebuild_cache();
        }
        removed
    }

    /// Get a rule group by ID
    pub fn get_group(&self, group_id: &str) -> Option<RuleGroup> {
        self.groups.get(group_id).map(|g| g.clone())
    }

    /// Get all rule groups
    pub fn get_all_groups(&self) -> Vec<RuleGroup> {
        let mut groups: Vec<_> = self.groups.iter().map(|r| r.value().clone()).collect();
        groups.sort_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.id.cmp(&right.id))
        });
        groups
    }

    /// Toggle a rule group's enabled state
    pub fn toggle_group(&self, group_id: &str, enabled: bool) -> bool {
        if let Some(mut group) = self.groups.get_mut(group_id) {
            group.enabled = enabled;
            drop(group);
            self.rebuild_cache();
            true
        } else {
            false
        }
    }

    /// Rebuild the compiled rules cache
    fn rebuild_cache(&self) {
        let _rebuild_guard = self.rebuild_lock.lock();
        let mut compiled = Vec::new();

        let mut groups: Vec<_> = self.groups.iter().map(|r| r.value().clone()).collect();
        groups.sort_by(|left, right| {
            left.priority
                .cmp(&right.priority)
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.id.cmp(&right.id))
        });

        let mut has_debug_rules = false;
        let mut any_external_includes = false;
        for group in groups {
            if !any_external_includes
                && group
                    .raw_content
                    .lines()
                    .any(super::external::is_external_include)
            {
                any_external_includes = true;
            }
            if !group.enabled {
                continue;
            }
            let inline = Arc::new(group.inline_values.clone());
            let mut rules: Vec<_> = group.rules.iter().filter(|rule| rule.enabled).collect();
            // Rules stay in source order (top to bottom, groups in list order).
            // When several set the same thing the applicator lets the first
            // one win, like Whistle.
            rules.sort_by_key(|rule| rule.priority);
            for rule in rules {
                if !has_debug_rules
                    && rule
                        .actions
                        .iter()
                        .any(|a| matches!(a, RuleAction::Debug { .. }))
                {
                    has_debug_rules = true;
                }
                let wildcard_regex = match &rule.pattern {
                    Pattern::Wildcard(pat) if pat.contains("**") => compile_whistle_wildcard(pat),
                    _ => None,
                };
                let compiled_url_filters = rule
                    .filters
                    .as_ref()
                    .and_then(CompiledUrlFilters::from_filters);
                let can_match_host_fallback = match &rule.pattern {
                    Pattern::PathPrefix(_) | Pattern::Port(_) => false,
                    Pattern::Exact(s) if s.contains("://") || s.contains('/') => false,
                    Pattern::Url { path: Some(_), .. }
                    | Pattern::NoSchema { path: Some(_), .. } => false,
                    Pattern::Wildcard(pat) if pat.contains("://") || pat.contains('/') => false,
                    _ => true,
                };
                let has_response_actions = rule.actions.iter().any(RuleAction::is_response_action);
                compiled.push(CompiledRule {
                    rule: Arc::new((*rule).clone()),
                    inline_values: Arc::clone(&inline),
                    wildcard_regex,
                    compiled_url_filters,
                    can_match_host_fallback,
                    has_response_actions,
                });
            }
        }

        let mut host_index: HashMap<String, Vec<usize>> = HashMap::new();
        let mut fallback = Vec::new();
        for (index, compiled_rule) in compiled.iter().enumerate() {
            let indexed_host = (!compiled_rule.rule.negated)
                .then(|| indexed_pattern_host(&compiled_rule.rule.pattern))
                .flatten();
            if let Some(host) = indexed_host {
                host_index.entry(host).or_default().push(index);
            } else {
                fallback.push(index);
            }
        }

        let has_active = !compiled.is_empty();
        let mut compiled_guard = self.compiled_rules.write();
        *compiled_guard = CompiledRuleSet {
            rules: compiled,
            host_index,
            fallback,
            has_debug_rules,
        };
        self.has_active_rules.store(has_active, Ordering::Release);
        self.has_external_includes
            .store(any_external_includes, Ordering::Release);
    }

    /// Lock-free fast check for whether any rule group references `@file` external includes.
    #[inline]
    pub fn has_external_includes(&self) -> bool {
        self.has_external_includes.load(Ordering::Acquire)
    }

    /// Lock-free fast check for whether any enabled rules exist at all.
    #[inline]
    pub fn has_active_rules(&self) -> bool {
        self.has_active_rules.load(Ordering::Acquire)
    }

    /// Match a request against all rules
    ///
    /// # Arguments
    /// * `method` - HTTP method (GET, POST, etc.)
    /// * `host` - Request host (without port)
    /// * `path` - Request path (including leading /)
    /// * `protocol` - Protocol (http, https, ws, wss)
    /// * `port` - Request port
    /// * `headers` - Request headers
    pub fn match_request(
        &self,
        method: &str,
        host: &str,
        path: &str,
        protocol: &str,
        port: u16,
        headers: &HashMap<String, String>,
    ) -> Vec<MatchedRule> {
        self.match_request_with_client_ip(method, host, path, protocol, port, headers, None)
    }

    /// Match a request and include client IP context for whistle `i:` /
    /// `clientIp:` filters.
    #[allow(clippy::too_many_arguments)]
    pub fn match_request_with_client_ip(
        &self,
        method: &str,
        host: &str,
        path: &str,
        protocol: &str,
        port: u16,
        headers: &HashMap<String, String>,
        client_ip: Option<&str>,
    ) -> Vec<MatchedRule> {
        // Lock-free fast path when no enabled rules exist (common browsing case).
        if !self.has_active_rules.load(Ordering::Acquire) {
            return Vec::new();
        }

        let compiled = self.compiled_rules.read();
        if compiled.rules.is_empty() {
            return Vec::new();
        }

        // Canonicalize host once (strips IPv6 `[...]`, single-colon `:port`,
        // trailing FQDN `.`, and lowercases uppercase ASCII with zero heap
        // allocation when already normalized).
        let norm_host = normalize_index_host_cow(host);
        let norm_str: &str = norm_host.as_ref();
        let host_is_ip = norm_str.parse::<std::net::IpAddr>().is_ok();

        // Gather candidate buckets via zero-allocation &str lookups into host_index.
        let mut single_slice: Option<&[usize]> = None;
        let mut merged_indices: Option<Vec<usize>> = None;

        if !compiled.fallback.is_empty() {
            single_slice = Some(&compiled.fallback);
        }

        if !compiled.host_index.is_empty() {
            let mut visit_bucket = |key: &str| {
                if let Some(indices) = compiled.host_index.get(key) {
                    if let Some(vec) = merged_indices.as_mut() {
                        vec.extend_from_slice(indices);
                    } else if let Some(first) = single_slice.take() {
                        let mut vec = Vec::with_capacity(first.len() + indices.len());
                        vec.extend_from_slice(first);
                        vec.extend_from_slice(indices);
                        merged_indices = Some(vec);
                    } else {
                        single_slice = Some(indices.as_slice());
                    }
                }
            };

            visit_bucket(norm_str);
            if !host_is_ip {
                for (index, byte) in norm_str.bytes().enumerate() {
                    if byte == b'.' && index + 1 < norm_str.len() {
                        visit_bucket(&norm_str[index + 1..]);
                    }
                }
            }
        }

        // Zero candidate rules matched this host and there are no fallback rules —
        // skip URL construction and return immediately.
        let candidates: &[usize] = if let Some(ref mut vec) = merged_indices {
            vec.sort_unstable();
            vec.dedup();
            vec.as_slice()
        } else if let Some(slice) = single_slice {
            slice
        } else {
            return Vec::new();
        };

        // Whistle URL normalization: ensure trailing / after bare hostname
        let normalized_path = if path.is_empty() { "/" } else { path };
        let path_no_frag = normalized_path
            .split_once('#')
            .map(|(before, _)| before)
            .unwrap_or(normalized_path);
        let (path_only, query_only) = match path_no_frag.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (path_no_frag, None),
        };

        let proto_cow: Cow<'_, str> = if protocol.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(protocol.to_ascii_lowercase())
        } else {
            Cow::Borrowed(protocol)
        };
        let default_port = match proto_cow.as_ref() {
            "https" | "wss" => 443,
            _ => 80,
        };
        let url_host: Cow<'_, str> = if host_is_ip && norm_str.contains(':') {
            Cow::Owned(format!("[{norm_str}]"))
        } else {
            Cow::Borrowed(norm_str)
        };
        let authority: Cow<'_, str> = if port == default_port {
            Cow::Borrowed(url_host.as_ref())
        } else {
            Cow::Owned(format!("{url_host}:{port}"))
        };

        let mut url = String::with_capacity(
            proto_cow.len() + 3 + authority.len() + normalized_path.len(),
        );
        url.push_str(&proto_cow);
        url.push_str("://");
        url.push_str(&authority);
        url.push_str(normalized_path);

        tracing::trace!(
            "RuleEngine::match_request - url: {}, candidates: {}/{}",
            url,
            candidates.len(),
            compiled.rules.len()
        );

        let target = MatchTarget {
            url: &url,
            scheme: &proto_cow,
            authority: &authority,
            host: &url_host,
            port,
            path: path_only,
            query: query_only,
            path_and_query: path_no_frag,
        };

        let mut matched_rules = Vec::new();
        for &cr_idx in candidates {
            let cr = &compiled.rules[cr_idx];

            // Fast pre-compiled multi-star wildcard path (zero cache lookup / zero Regex clone)
            let match_result = if let Some(ref re) = cr.wildcard_regex {
                if re.is_match(target.url) {
                    PatternMatchResult {
                        matched: true,
                        remaining_path: match &cr.rule.pattern {
                            Pattern::Wildcard(pat) => {
                                wildcard_remaining(pat, target.path_and_query)
                            }
                            _ => target.path_and_query.to_string(),
                        },
                    }
                } else {
                    PatternMatchResult {
                        matched: false,
                        remaining_path: String::new(),
                    }
                }
            } else {
                cr.rule.pattern.match_with_target(&target)
            };

            let host_match = if !match_result.matched && cr.can_match_host_fallback {
                // Try host-only match (bare normalized host and authority with port)
                cr.rule.pattern.matches_host(norm_str)
                    || (authority.as_ref() != norm_str && cr.rule.pattern.matches_host(&authority))
            } else {
                false
            };

            let mut matched = match_result.matched || host_match;

            // Apply negation (whistle ! prefix)
            if cr.rule.negated {
                matched = !matched;
            }

            if !matched {
                continue;
            }

            // Check filter conditions using pre-compiled URL filter regexes when present
            if let Some(filters) = &cr.rule.filters {
                let ctx = FilterContext {
                    method,
                    protocol,
                    port,
                    request_headers: headers,
                    response_headers: None,
                    url: &url,
                    client_ip,
                    status_code: None,
                    body: None,
                    content_type: headers.get("content-type").map(String::as_str),
                };
                if !filters.matches_engine_prefilter(&ctx, cr.has_response_actions) {
                    continue;
                }
                if let Some(ref url_filters) = cr.compiled_url_filters {
                    if !url_filters.matches(&ctx) {
                        continue;
                    }
                }
            }

            tracing::trace!(
                "Rule MATCHED - pattern: {:?}, remaining_path: {}",
                cr.rule.pattern,
                match_result.remaining_path
            );

            let remaining_path = if match_result.matched {
                match_result.remaining_path
            } else {
                normalized_path.to_string()
            };

            matched_rules.push(MatchedRule {
                rule: Arc::clone(&cr.rule),
                remaining_path,
                inline_values: Arc::clone(&cr.inline_values),
            });
        }

        matched_rules
    }

    /// Check if any enabled rule has a debug action
    pub fn has_active_debug_rules(&self) -> bool {
        if !self.has_active_rules.load(Ordering::Acquire) {
            return false;
        }
        self.compiled_rules.read().has_debug_rules
    }
}

fn indexed_pattern_host(pattern: &super::types::Pattern) -> Option<String> {
    use super::types::Pattern;

    match pattern {
        Pattern::Domain(host) => extract_indexable_host_suffix(host),
        Pattern::Url { host, .. } | Pattern::NoSchema { host, .. } => {
            extract_indexable_host_suffix(host)
        }
        Pattern::Wildcard(pat) => {
            // Strip optional leading whistle exact-match `^`, scheme, and path/query
            // to find a concrete domain suffix (e.g. `^https://**.static.example.com/assets/**`
            // -> `static.example.com`).
            let s = pat.strip_prefix('^').unwrap_or(pat.as_str());
            let after_scheme = if let Some((_, rest)) = s.split_once("://") {
                rest
            } else if let Some(rest) = s.strip_prefix("//") {
                rest
            } else {
                s
            };
            let host_part = after_scheme.split(['/', '?', '#']).next()?;
            extract_indexable_host_suffix(host_part)
        }
        Pattern::Exact(url) => {
            let parsed = if url.contains("://") {
                url::Url::parse(url)
            } else {
                url::Url::parse(&format!("http://{url}"))
            }
            .ok()?;
            Some(normalize_index_host_cow(parsed.host_str()?).into_owned())
        }
        _ => None,
    }
}

/// Extract a concrete lowercase host or trailing dot-separated domain suffix
/// safe to index in `host_index`.
///
/// Examples:
/// * `api.example.com` -> `Some("api.example.com")`
/// * `*.api.example.com` -> `Some("api.example.com")`
/// * `**.static.example.com` -> `Some("static.example.com")`
/// * `***.example.com` -> `Some("example.com")`
/// * `example.*` or `*` -> `None` (must remain in fallback)
fn extract_indexable_host_suffix(raw_host: &str) -> Option<String> {
    let norm = normalize_index_host_cow(raw_host);
    let host = norm.as_ref();
    if host.is_empty() {
        return None;
    }
    if !host.contains(['*', '?']) {
        return Some(host.to_string());
    }
    // Find the last wildcard character; everything after the next `.` is a
    // concrete suffix that `match_request_with_client_ip` visits when walking
    // dot-suffixes of the request host!
    let last_wc = host.rfind(['*', '?'])?;
    let tail = &host[last_wc + 1..];
    let suffix = tail.strip_prefix('.')?;
    if suffix.is_empty() || suffix.contains(['*', '?']) {
        return None;
    }
    // Require at least one dot in the suffix (e.g. `example.com`, not bare TLD `com`)
    // so generic `*.com` doesn't over-bucket; single-label `*.localhost` is ok only if no dot?
    // Wait: indexing `com` is still strictly narrower than `fallback` (which runs on ALL domains)!
    Some(suffix.to_string())
}

fn normalize_index_host_cow(host: &str) -> Cow<'_, str> {
    let stripped = if let Some(rest) = host.strip_prefix('[') {
        if let Some((inner, _)) = rest.split_once(']') {
            inner
        } else {
            host
        }
    } else if let Some((h, port)) = host.rsplit_once(':') {
        // Only strip `:port` when there is a single colon (`hostname:port` or
        // `ipv4:port`). Unbracketed IPv6 literals (`::1`, `2001:db8::1`) have
        // multiple colons and must not lose their final hextet.
        if !h.contains(':') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            host
        }
    } else {
        host
    };
    let stripped = stripped.trim_end_matches('.');

    if stripped.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(stripped.to_ascii_lowercase())
    } else {
        Cow::Borrowed(stripped)
    }
}

impl Default for RuleEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::types::{Pattern, RuleFilters};

    fn create_test_group(id: &str, rules: Vec<Rule>) -> RuleGroup {
        RuleGroup {
            id: id.to_string(),
            name: "Test".to_string(),
            folder: None,
            rules,
            enabled: true,
            priority: 0,
            raw_content: String::new(),
            created_at: 0,
            updated_at: 0,
            inline_values: HashMap::new(),
        }
    }

    fn make_rule(pattern: Pattern, actions: Vec<RuleAction>) -> Rule {
        Rule {
            id: "test".to_string(),
            pattern,
            filters: None,
            actions,
            enabled: true,
            priority: 0,
            raw_line: String::new(),
            negated: false,
        }
    }

    #[test]
    fn test_filter_method_matching() {
        let engine = RuleEngine::new();

        let rule = Rule {
            id: "test".to_string(),
            pattern: Pattern::Domain("example.com".to_string()),
            filters: Some(RuleFilters {
                methods: vec!["POST".to_string()],
                ..Default::default()
            }),
            actions: vec![RuleAction::StatusCode { code: 200 }],
            enabled: true,
            priority: 0,
            raw_line: "example.com m:POST statusCode://200".to_string(),
            negated: false,
        };

        engine.upsert_group(create_test_group("test-group", vec![rule]));

        let matches =
            engine.match_request("POST", "example.com", "/", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 1);

        let matches =
            engine.match_request("GET", "example.com", "/", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 0);
    }

    #[test]
    fn test_filter_protocol_matching() {
        let engine = RuleEngine::new();

        let rule = Rule {
            id: "test".to_string(),
            pattern: Pattern::Domain("example.com".to_string()),
            filters: Some(RuleFilters {
                protocols: vec!["https".to_string()],
                ..Default::default()
            }),
            actions: vec![RuleAction::StatusCode { code: 200 }],
            enabled: true,
            priority: 0,
            raw_line: "example.com p:https statusCode://200".to_string(),
            negated: false,
        };

        engine.upsert_group(create_test_group("test-group", vec![rule]));

        let matches =
            engine.match_request("GET", "example.com", "/", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 1);

        let matches = engine.match_request("GET", "example.com", "/", "http", 80, &HashMap::new());
        assert_eq!(matches.len(), 0);
    }

    #[test]
    fn test_no_filter_matches_all() {
        let engine = RuleEngine::new();

        let rule = make_rule(
            Pattern::Domain("example.com".to_string()),
            vec![RuleAction::StatusCode { code: 200 }],
        );

        engine.upsert_group(create_test_group("test-group", vec![rule]));

        let matches =
            engine.match_request("GET", "example.com", "/", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 1);

        let matches = engine.match_request("POST", "example.com", "/", "http", 80, &HashMap::new());
        assert_eq!(matches.len(), 1);
    }

    #[test]
    fn test_url_pattern_matching() {
        use crate::rules::parser::parse_rules;

        let engine = RuleEngine::new();

        let rules =
            parse_rules("https://v.qq.com/biu/u/history/ http://127.0.0.1:3000/browser").unwrap();
        assert_eq!(rules.len(), 1);

        engine.upsert_group(create_test_group("test-group", rules));

        // Exact path match
        let matches = engine.match_request(
            "GET",
            "v.qq.com",
            "/biu/u/history/",
            "https",
            443,
            &HashMap::new(),
        );
        assert_eq!(matches.len(), 1, "Should match exact path");

        // Subpath
        let matches = engine.match_request(
            "GET",
            "v.qq.com",
            "/biu/u/history/page/1",
            "https",
            443,
            &HashMap::new(),
        );
        assert_eq!(matches.len(), 1, "Should match subpath");

        // Non-matching path
        let matches = engine.match_request(
            "GET",
            "v.qq.com",
            "/other/path",
            "https",
            443,
            &HashMap::new(),
        );
        assert_eq!(matches.len(), 0, "Should not match different path");
    }

    #[test]
    fn test_url_normalization_empty_path() {
        let engine = RuleEngine::new();

        let rule = make_rule(
            Pattern::Domain("example.com".to_string()),
            vec![RuleAction::StatusCode { code: 200 }],
        );

        engine.upsert_group(create_test_group("test-group", vec![rule]));

        // Empty path should be normalized to /
        let matches = engine.match_request("GET", "example.com", "", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 1);
    }

    #[test]
    fn test_negated_rule() {
        let engine = RuleEngine::new();

        let rule = Rule {
            negated: true,
            ..make_rule(
                Pattern::Domain("example.com".to_string()),
                vec![RuleAction::StatusCode { code: 200 }],
            )
        };

        engine.upsert_group(create_test_group("test-group", vec![rule]));

        // example.com should NOT match (negated)
        let matches =
            engine.match_request("GET", "example.com", "/", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 0);

        // other.com SHOULD match (negated domain doesn't match → inverted → matches)
        let matches = engine.match_request("GET", "other.com", "/", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 1);
    }

    #[test]
    fn test_port_pattern_matching() {
        let engine = RuleEngine::new();

        let rule = make_rule(
            Pattern::Port(8080),
            vec![RuleAction::StatusCode { code: 200 }],
        );

        engine.upsert_group(create_test_group("test-group", vec![rule]));

        let matches =
            engine.match_request("GET", "example.com", "/", "http", 8080, &HashMap::new());
        assert_eq!(matches.len(), 1);

        let matches =
            engine.match_request("GET", "example.com", "/", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 0);
    }

    #[test]
    fn test_url_pattern_preserves_non_default_port() {
        use crate::rules::parser::parse_rules;

        let engine = RuleEngine::new();
        let rules = parse_rules("https://example.com:8443/api statusCode://204").unwrap();
        engine.upsert_group(create_test_group("ports", rules));

        assert_eq!(
            engine
                .match_request(
                    "GET",
                    "example.com",
                    "/api/users",
                    "https",
                    8443,
                    &HashMap::new(),
                )
                .len(),
            1
        );
        assert!(engine
            .match_request(
                "GET",
                "example.com",
                "/api/users",
                "https",
                443,
                &HashMap::new(),
            )
            .is_empty());

        let bare_engine = RuleEngine::new();
        let bare_rules = parse_rules("example.com:8443 statusCode://204").unwrap();
        bare_engine.upsert_group(create_test_group("bare-ports", bare_rules));
        assert_eq!(
            bare_engine
                .match_request("GET", "example.com", "/", "https", 8443, &HashMap::new(),)
                .len(),
            1
        );
    }

    #[test]
    fn test_higher_priorities_are_applied_last() {
        let engine = RuleEngine::new();

        let mut low_rule = make_rule(
            Pattern::Domain("example.com".to_string()),
            vec![RuleAction::StatusCode { code: 201 }],
        );
        low_rule.priority = 1;
        low_rule.raw_line = "low-rule".into();
        let mut high_rule = make_rule(
            Pattern::Domain("example.com".to_string()),
            vec![RuleAction::StatusCode { code: 202 }],
        );
        high_rule.priority = 10;
        high_rule.raw_line = "high-rule".into();

        let mut low_group = create_test_group("a-low", vec![high_rule]);
        low_group.priority = 1;
        let mut high_group = create_test_group("z-high", vec![low_rule]);
        high_group.priority = 10;
        engine.upsert_group(low_group);
        engine.upsert_group(high_group);

        let matches =
            engine.match_request("GET", "example.com", "/", "https", 443, &HashMap::new());
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].rule.raw_line, "high-rule");
        assert_eq!(matches[1].rule.raw_line, "low-rule");
    }

    #[test]
    fn test_domain_rules_use_host_index() {
        let engine = RuleEngine::new();
        let rules = (0..1_000)
            .map(|index| {
                make_rule(
                    Pattern::Domain(format!("host-{index}.example")),
                    vec![RuleAction::StatusCode { code: 200 }],
                )
            })
            .collect();
        engine.upsert_group(create_test_group("indexed", rules));

        let compiled = engine.compiled_rules.read();
        assert_eq!(compiled.host_index.len(), 1_000);
        assert!(compiled.fallback.is_empty());
        drop(compiled);

        let matches = engine.match_request(
            "GET",
            "host-777.example",
            "/api",
            "https",
            443,
            &HashMap::new(),
        );
        assert_eq!(matches.len(), 1);
    }

    #[test]
    #[ignore = "manual throughput benchmark"]
    fn benchmark_indexed_rule_matching() {
        let engine = RuleEngine::new();
        let rules = (0..10_000)
            .map(|index| {
                make_rule(
                    Pattern::Domain(format!("host-{index}.example")),
                    vec![RuleAction::StatusCode { code: 200 }],
                )
            })
            .collect();
        engine.upsert_group(create_test_group("benchmark", rules));

        let iterations = 100_000;
        let started = std::time::Instant::now();
        for _ in 0..iterations {
            let matches = engine.match_request(
                "GET",
                "host-7777.example",
                "/assets/app.js",
                "https",
                443,
                &HashMap::new(),
            );
            assert_eq!(matches.len(), 1);
        }
        let elapsed = started.elapsed();
        println!(
            "indexed rule matching: {} requests in {:?} ({:.0} req/s)",
            iterations,
            elapsed,
            iterations as f64 / elapsed.as_secs_f64()
        );
    }

    #[test]
    fn test_client_ip_filter_matching() {
        let engine = RuleEngine::new();

        let rule = Rule {
            id: "test".to_string(),
            pattern: Pattern::Domain("example.com".to_string()),
            filters: Some(RuleFilters {
                client_ips: vec!["127.0.0.1".to_string()],
                ..Default::default()
            }),
            actions: vec![RuleAction::StatusCode { code: 200 }],
            enabled: true,
            priority: 0,
            raw_line: "example.com clientIp:127.0.0.1 statusCode://200".to_string(),
            negated: false,
        };

        engine.upsert_group(create_test_group("test-group", vec![rule]));

        let matches = engine.match_request_with_client_ip(
            "GET",
            "example.com",
            "/",
            "https",
            443,
            &HashMap::new(),
            Some("127.0.0.1"),
        );
        assert_eq!(matches.len(), 1);

        let matches = engine.match_request_with_client_ip(
            "GET",
            "example.com",
            "/",
            "https",
            443,
            &HashMap::new(),
            Some("10.0.0.1"),
        );
        assert_eq!(matches.len(), 0);
    }

    #[test]
    fn test_vqq_include_filter_full_engine() {
        use crate::rules::parser::parse_rules;

        let engine = RuleEngine::new();

        let raw = r#"v.qq.com localhost:8080 includeFilter:///https?:\/\/v.qq.com\/(@|packages|common|node_modules|src|x\/(cover|page|skeleton)|__vite_hmr)/i
https://v.qq.com/assets/ http://localhost:8080/assets/"#;
        let rules = parse_rules(raw).unwrap();

        engine.upsert_group(create_test_group("vqq", rules));

        let headers = HashMap::new();

        // Should match rule 1 (v.qq.com domain + includeFilter matches x/cover)
        let matches = engine.match_request(
            "GET",
            "v.qq.com",
            "/x/cover/kcaoffbyy2l0b45/p4102qbmz2h.html",
            "https",
            443,
            &headers,
        );
        assert!(
            !matches.is_empty(),
            "Should match the v.qq.com rule with includeFilter for /x/cover/ path"
        );

        // Should NOT match rule 1 (includeFilter rejects), should NOT match rule 2 (path /other/)
        let matches = engine.match_request(
            "GET",
            "v.qq.com",
            "/other/stuff.html",
            "https",
            443,
            &headers,
        );
        assert_eq!(
            matches.len(),
            0,
            "Should NOT match any rule for /other/ path"
        );

        // Should match rule 2 (https://v.qq.com/assets/ prefix)
        let matches = engine.match_request(
            "GET",
            "v.qq.com",
            "/assets/js/main.js",
            "https",
            443,
            &headers,
        );
        assert!(!matches.is_empty(), "Should match the assets rule");
    }

    #[test]
    fn test_toggle_group_updates_active_fast_path() {
        let engine = RuleEngine::new();
        let rule = make_rule(
            Pattern::Domain("example.com".to_string()),
            vec![RuleAction::StatusCode { code: 200 }],
        );
        engine.upsert_group(create_test_group("g1", vec![rule]));
        assert_eq!(
            engine
                .match_request("GET", "example.com", "/", "https", 443, &HashMap::new())
                .len(),
            1
        );

        assert!(engine.toggle_group("g1", false));
        assert!(engine
            .match_request("GET", "example.com", "/", "https", 443, &HashMap::new())
            .is_empty());

        assert!(engine.toggle_group("g1", true));
        assert_eq!(
            engine
                .match_request("GET", "example.com", "/", "https", 443, &HashMap::new())
                .len(),
            1
        );
    }

    #[test]
    fn test_ipv6_and_uppercase_host_matching() {
        use crate::rules::parser::parse_rules;

        let engine = RuleEngine::new();
        let rules = parse_rules(
            "https://[::1]:8443/api statusCode://200\n\
             example.com statusCode://201\n\
             $https://exact.example.com/item statusCode://202",
        )
        .unwrap();
        engine.upsert_group(create_test_group("edge-hosts", rules));

        // Unbracketed IPv6 (`::1`, as passed by tunnel/http2 extract_authority_host)
        assert_eq!(
            engine
                .match_request("GET", "::1", "/api/v1", "https", 8443, &HashMap::new())
                .len(),
            1
        );
        // Bracketed IPv6 (`[::1]`, as returned by http::Uri::host)
        assert_eq!(
            engine
                .match_request("GET", "[::1]", "/api/v1", "https", 8443, &HashMap::new())
                .len(),
            1
        );
        // Mixed-case Host header + trailing FQDN dot
        assert_eq!(
            engine
                .match_request(
                    "GET",
                    "Sub.Example.COM.",
                    "/hello",
                    "HTTPS",
                    443,
                    &HashMap::new()
                )
                .len(),
            1
        );
        // Exact match with uppercase host and fragment without query
        // (matches both `example.com` domain rule and `$https://exact.example.com/item`)
        let exact_matches = engine.match_request(
            "GET",
            "Exact.Example.COM",
            "/item#section",
            "https",
            443,
            &HashMap::new(),
        );
        assert_eq!(exact_matches.len(), 2);
        assert!(exact_matches
            .iter()
            .any(|m| m.rule.raw_line.starts_with("$https://exact.example.com/item")));
    }
}
