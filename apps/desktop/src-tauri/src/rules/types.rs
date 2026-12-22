//! Rule types for whistle-compatible proxy rules
//!
//! This module defines the core types for rule matching and actions,
//! with full compatibility for whistle rule syntax.

use moka::sync::Cache;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

/// A rule group containing multiple rules
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleGroup {
    pub id: String,
    pub name: String,
    /// Optional Whistle folder name. Whistle encodes folder markers as keys
    /// prefixed with `\r`; keeping the folder separate preserves file names and
    /// rule text exactly during import.
    #[serde(default)]
    pub folder: Option<String>,
    pub enabled: bool,
    pub priority: i32,
    pub rules: Vec<Rule>,
    pub raw_content: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Inline `{name}` value definitions declared inside this group's raw
    /// content via fenced ```` ``` name\n…\n``` ```` blocks.
    /// Whistle-compatible: inline definitions take precedence over the
    /// global Values store during resolution.
    #[serde(default)]
    pub inline_values: HashMap<String, String>,
}

/// A single proxy rule
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub pattern: Pattern,
    pub filters: Option<RuleFilters>,
    pub actions: Vec<RuleAction>,
    pub enabled: bool,
    pub priority: i32,
    pub raw_line: String,
    /// If true, the match result is inverted (whistle `!` prefix)
    #[serde(default)]
    pub negated: bool,
}

/// Filters for conditional rule matching (whistle compatible)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleFilters {
    /// Match specific HTTP methods (GET, POST, etc.)
    #[serde(default)]
    pub methods: Vec<String>,
    /// Match specific protocols (http, https, ws, wss)
    #[serde(default)]
    pub protocols: Vec<String>,
    /// Match specific ports
    #[serde(default)]
    pub ports: Vec<u16>,
    /// Match requests with specific headers
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Match requests/responses with specific content types (ct:, contentType:)
    #[serde(default)]
    pub content_types: Vec<String>,
    /// Match request-only content types (reqContentType:)
    #[serde(default)]
    pub req_content_types: Vec<String>,
    /// Match response-only content types (resContentType:)
    #[serde(default)]
    pub res_content_types: Vec<String>,
    /// Exclude patterns (for excludeFilter) - supports regex
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Include only patterns (for includeFilter) - supports regex
    #[serde(default)]
    pub include: Vec<String>,
    /// Match specific client IPs (i:, ip:, clientIp:)
    #[serde(default)]
    pub client_ips: Vec<String>,
    /// Match specific hosts (h:, host:, hostname:)
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Match specific status codes (s:, statusCode:) - for response matching
    #[serde(default)]
    pub status_codes: Vec<u16>,
}

/// Runtime context used to evaluate whistle filters. Some filters are only
/// known after the upstream response arrives (for example status code and
/// response headers), so request and response rule application use different
/// subsets of this context.
pub struct FilterContext<'a> {
    pub method: &'a str,
    pub protocol: &'a str,
    pub port: u16,
    pub request_headers: &'a HashMap<String, String>,
    pub response_headers: Option<&'a HashMap<String, String>>,
    pub url: &'a str,
    pub client_ip: Option<&'a str>,
    pub status_code: Option<u16>,
    pub body: Option<&'a str>,
    pub content_type: Option<&'a str>,
}

impl RuleFilters {
    pub fn is_empty(&self) -> bool {
        self.methods.is_empty()
            && self.protocols.is_empty()
            && self.ports.is_empty()
            && self.headers.is_empty()
            && self.content_types.is_empty()
            && self.req_content_types.is_empty()
            && self.res_content_types.is_empty()
            && self.exclude.is_empty()
            && self.include.is_empty()
            && self.client_ips.is_empty()
            && self.hosts.is_empty()
            && self.status_codes.is_empty()
    }

    /// Check if filters match a request
    pub fn matches(
        &self,
        method: &str,
        protocol: &str,
        port: u16,
        headers: &HashMap<String, String>,
        url: &str,
    ) -> bool {
        self.matches_request(method, protocol, port, headers, url, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn matches_request(
        &self,
        method: &str,
        protocol: &str,
        port: u16,
        headers: &HashMap<String, String>,
        url: &str,
        client_ip: Option<&str>,
        body: Option<&str>,
    ) -> bool {
        self.matches_context(FilterContext {
            method,
            protocol,
            port,
            request_headers: headers,
            response_headers: None,
            url,
            client_ip,
            status_code: None,
            body,
            content_type: headers.get("content-type").map(String::as_str),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn matches_response(
        &self,
        method: &str,
        protocol: &str,
        port: u16,
        request_headers: &HashMap<String, String>,
        response_headers: &HashMap<String, String>,
        url: &str,
        status_code: u16,
        content_type: Option<&str>,
    ) -> bool {
        self.matches_context(FilterContext {
            method,
            protocol,
            port,
            request_headers,
            response_headers: Some(response_headers),
            url,
            client_ip: None,
            status_code: Some(status_code),
            body: None,
            content_type: content_type
                .or_else(|| response_headers.get("content-type").map(String::as_str)),
        })
    }

    /// Check all non-URL-pattern filters (method, protocol, port, headers,
    /// content-type, client IP, status code, hosts) — used alongside
    /// [`CompiledUrlFilters`] on the hot path so regexes are evaluated directly
    /// from pre-compiled `Regex` objects without cache lookups.
    pub(crate) fn matches_non_url_context(&self, ctx: &FilterContext<'_>) -> bool {
        self.matches_non_url_context_inner(ctx, false)
    }

    /// Request-stage prefilter used by [`RuleEngine::match_request_with_client_ip`].
    /// When `defer_response_filters` is true (because the rule has response-stage
    /// actions), `content_types` and `headers` are deferred to the applicator so
    /// body-less `GET` requests with `ct:json` / `resContentType:html` /
    /// response header filters still reach `apply_response_rules`.
    pub(crate) fn matches_engine_prefilter(
        &self,
        ctx: &FilterContext<'_>,
        defer_response_filters: bool,
    ) -> bool {
        self.matches_non_url_context_inner(ctx, defer_response_filters)
    }

    fn matches_non_url_context_inner(
        &self,
        ctx: &FilterContext<'_>,
        defer_response_filters: bool,
    ) -> bool {
        if !self.methods.is_empty()
            && !self
                .methods
                .iter()
                .any(|m| m.eq_ignore_ascii_case(ctx.method))
        {
            return false;
        }
        if !self.protocols.is_empty()
            && !self
                .protocols
                .iter()
                .any(|p| p.eq_ignore_ascii_case(ctx.protocol))
        {
            return false;
        }
        if !self.ports.is_empty() && !self.ports.contains(&ctx.port) {
            return false;
        }
        if !(defer_response_filters && ctx.response_headers.is_none()) {
            for (key, expected_value) in &self.headers {
                let value = if key.bytes().all(|b| !b.is_ascii_uppercase()) {
                    ctx.request_headers.get(key.as_str()).or_else(|| {
                        ctx.response_headers
                            .and_then(|headers| headers.get(key.as_str()))
                    })
                } else {
                    let key_lower = key.to_ascii_lowercase();
                    ctx.request_headers.get(&key_lower).or_else(|| {
                        ctx.response_headers
                            .and_then(|headers| headers.get(&key_lower))
                    })
                };
                match value {
                    Some(value) if header_value_matches(value, expected_value) => {}
                    _ => return false,
                }
            }
        }
        if !self.req_content_types.is_empty() {
            let Some(req_ct) = ctx.request_headers.get("content-type").map(String::as_str) else {
                return false;
            };
            if !self
                .req_content_types
                .iter()
                .any(|t| contains_ignore_ascii_case(req_ct, t))
            {
                return false;
            }
        }
        if !self.res_content_types.is_empty() && ctx.status_code.is_some() {
            let Some(res_ct) = ctx.content_type else {
                return false;
            };
            if !self
                .res_content_types
                .iter()
                .any(|t| contains_ignore_ascii_case(res_ct, t))
            {
                return false;
            }
        }
        if !self.content_types.is_empty()
            && !(defer_response_filters && ctx.status_code.is_none())
        {
            let Some(ct) = ctx.content_type else {
                return false;
            };
            if !self
                .content_types
                .iter()
                .any(|t| contains_ignore_ascii_case(ct, t))
            {
                return false;
            }
        }
        if !self.client_ips.is_empty() {
            if let Some(client_ip) = ctx.client_ip {
                if !self.client_ips.iter().any(|pattern| {
                    client_ip == pattern
                        || wildcard_match(pattern, client_ip)
                        || pattern_matches(pattern, client_ip)
                }) {
                    return false;
                }
            }
        }
        if !self.status_codes.is_empty() {
            if let Some(status_code) = ctx.status_code {
                if !self.status_codes.contains(&status_code) {
                    return false;
                }
            }
        }
        if !self.hosts.is_empty() {
            if let Some(h) = extract_url_host_fast(ctx.url) {
                let h_lower: std::borrow::Cow<'_, str> =
                    if h.bytes().any(|b| b.is_ascii_uppercase()) {
                        std::borrow::Cow::Owned(h.to_ascii_lowercase())
                    } else {
                        std::borrow::Cow::Borrowed(h)
                    };
                if !self.hosts.iter().any(|pattern| {
                    let p_lower: std::borrow::Cow<'_, str> =
                        if pattern.bytes().any(|b| b.is_ascii_uppercase()) {
                            std::borrow::Cow::Owned(pattern.to_ascii_lowercase())
                        } else {
                            std::borrow::Cow::Borrowed(pattern.as_str())
                        };
                    domain_matches(&h_lower, &p_lower) || wildcard_match(&p_lower, &h_lower)
                }) {
                    return false;
                }
            }
        }
        true
    }

    pub fn matches_context(&self, ctx: FilterContext<'_>) -> bool {
        if !self.matches_non_url_context(&ctx) {
            return false;
        }
        // Whistle: any matching exclude rejects, and when includes are given at
        // least one of them has to match.
        !self
            .exclude
            .iter()
            .any(|p| filter_entry_matches(p, &ctx) == Some(true))
            && (self.include.is_empty()
                || self
                    .include
                    .iter()
                    .any(|p| filter_entry_matches(p, &ctx) != Some(false)))
    }

    /// Whether the outcome depends on the response, i.e. can't be decided while
    /// the request is being processed.
    pub(crate) fn depends_on_response(&self) -> bool {
        !self.status_codes.is_empty()
            || !self.res_content_types.is_empty()
            || self
                .include
                .iter()
                .chain(&self.exclude)
                .any(|p| matches!(property_filter(p), Some(("s", _))))
    }
}

/// Recognize the property forms accepted inside `includeFilter://` and
/// `excludeFilter://` (`m:GET`, `s:404`, `h:name=value`, `i:1.2.3.4`,
/// `p:https`, `port:443`), returning a normalized key and the expected value.
pub(crate) fn property_filter(entry: &str) -> Option<(&'static str, &str)> {
    let (key, value) = entry.split_once(':')?;
    if value.starts_with("//") {
        return None;
    }
    let key = match key {
        "m" | "method" => "m",
        "s" | "statusCode" => "s",
        "h" | "header" | "reqH" | "resH" => "h",
        "i" | "ip" | "clientIp" => "i",
        "p" | "protocol" => "p",
        "port" => "port",
        _ => return None,
    };
    Some((key, value))
}

/// Evaluate one include/exclude entry. `None` means the entry looks at
/// response data that isn't known yet.
fn filter_entry_matches(entry: &str, ctx: &FilterContext<'_>) -> Option<bool> {
    let Some((key, value)) = property_filter(entry) else {
        return Some(pattern_matches(entry, ctx.url));
    };
    let any = |matches: &dyn Fn(&str) -> bool| value.split(',').any(|v| matches(v.trim()));
    match key {
        "m" => Some(any(&|v| v.eq_ignore_ascii_case(ctx.method))),
        "p" => Some(any(&|v| v.eq_ignore_ascii_case(ctx.protocol))),
        "port" => Some(any(&|v| v.parse() == Ok(ctx.port))),
        "i" => ctx
            .client_ip
            .map(|ip| any(&|v| v == ip || wildcard_match(v, ip))),
        "s" => ctx
            .status_code
            .map(|status| any(&|v| wildcard_match(&v.replace('x', "?"), &status.to_string()))),
        _ => {
            let (name, expected) = value.split_once('=').unwrap_or((value, ""));
            let name = name.trim().to_ascii_lowercase();
            let found = ctx
                .request_headers
                .get(&name)
                .or_else(|| ctx.response_headers.and_then(|headers| headers.get(&name)));
            match found {
                Some(found) => Some(header_value_matches(found, expected.trim())),
                None if ctx.response_headers.is_none() => None,
                None => Some(false),
            }
        }
    }
}

/// Pre-compiled include/exclude URL filter matchers stored on `CompiledRule`
/// so hot-path matching evaluates regexes directly with zero cache lookups.
pub(crate) enum CompiledFilterEntry {
    Regex(Regex),
    /// `*/api`, `*.a.com/x`: the same wildcards as in rule patterns.
    Wildcard(String),
    Literal(String),
    /// `m:GET`, `s:404`, …: evaluated against the request instead of the URL.
    Property(String),
}

impl CompiledFilterEntry {
    fn compile(pattern: &str) -> Self {
        if property_filter(pattern).is_some() {
            return Self::Property(pattern.to_string());
        }
        let looks_like_regex = pattern.starts_with('/')
            || pattern.starts_with('^')
            || pattern.contains(".*")
            || pattern.ends_with('$');
        if !looks_like_regex {
            return if pattern.contains('*') {
                Self::Wildcard(pattern.to_string())
            } else {
                Self::Literal(pattern.to_string())
            };
        }
        match compile_filter_pattern(pattern) {
            CachedFilterPattern::Regex(re) => Self::Regex(re),
            CachedFilterPattern::Literal => Self::Literal(pattern.to_string()),
        }
    }

    #[inline]
    fn is_match(&self, ctx: &FilterContext<'_>) -> Option<bool> {
        match self {
            Self::Regex(re) => Some(re.is_match(ctx.url)),
            Self::Wildcard(s) => Some(whistle_wildcard_match(s, ctx.url)),
            Self::Literal(s) => Some(ctx.url.contains(s.as_str())),
            Self::Property(entry) => filter_entry_matches(entry, ctx),
        }
    }
}

pub(crate) struct CompiledUrlFilters {
    exclude: Vec<CompiledFilterEntry>,
    include: Vec<CompiledFilterEntry>,
}

impl CompiledUrlFilters {
    pub(crate) fn from_filters(filters: &RuleFilters) -> Option<Self> {
        if filters.exclude.is_empty() && filters.include.is_empty() {
            return None;
        }
        Some(Self {
            exclude: filters
                .exclude
                .iter()
                .map(|p| CompiledFilterEntry::compile(p))
                .collect(),
            include: filters
                .include
                .iter()
                .map(|p| CompiledFilterEntry::compile(p))
                .collect(),
        })
    }

    #[inline]
    pub(crate) fn matches(&self, ctx: &FilterContext<'_>) -> bool {
        !self.exclude.iter().any(|e| e.is_match(ctx) == Some(true))
            && (self.include.is_empty()
                || self.include.iter().any(|e| e.is_match(ctx) != Some(false)))
    }
}

fn header_value_matches(value: &str, expected: &str) -> bool {
    if expected.starts_with('/') || expected.starts_with('^') || expected.contains(".*") {
        pattern_matches(expected, value)
    } else {
        contains_ignore_ascii_case(value, expected)
    }
}

#[inline]
pub(crate) fn domain_matches(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.');
    let domain = domain.trim_end_matches('.');
    host.eq_ignore_ascii_case(domain)
        || (host.len() > domain.len()
            && host.as_bytes()[host.len() - domain.len()..]
                .eq_ignore_ascii_case(domain.as_bytes())
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

#[inline]
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = needle.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        return hb
            .windows(nb.len())
            .any(|window| window.eq_ignore_ascii_case(nb));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

#[inline]
fn extract_url_host_fast(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map(|(_, r)| r)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    if authority.starts_with('[') {
        let end = authority.find(']')?;
        return Some(&authority[..=end]).filter(|h| h.len() > 2);
    }
    Some(
        authority
            .split_once(':')
            .map(|(host, _)| host)
            .unwrap_or(authority),
    )
    .filter(|h| !h.is_empty())
}

mod regex_serde {
    use regex::Regex;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(regex: &Regex, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(regex.as_str())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Regex, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Regex::new(&raw).map_err(serde::de::Error::custom)
    }
}

/// Pattern for matching requests
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum Pattern {
    /// Exact match (whistle `$pattern` prefix)
    Exact(String),
    /// Wildcard pattern (e.g., *.example.com)
    Wildcard(String),
    /// Regular expression
    #[serde(with = "regex_serde")]
    Regex(Regex),
    /// Path prefix match (starts with /)
    PathPrefix(String),
    /// Match all
    All,
    /// Domain match (matches host and all subdomains)
    Domain(String),
    /// URL pattern with protocol (e.g., https://example.com/path)
    Url {
        protocol: Option<String>,
        host: String,
        path: Option<String>,
    },
    /// Port pattern (whistle `:port` syntax, matches any URL with that port)
    Port(u16),
    /// No-schema pattern (whistle `//host/path`, matches any protocol)
    NoSchema { host: String, path: Option<String> },
}

/// Result of pattern matching, containing match info and remaining path
#[derive(Debug, Clone)]
pub struct PatternMatchResult {
    /// Whether the pattern matched
    pub matched: bool,
    /// The remaining path after the matched prefix (for path appending)
    pub remaining_path: String,
}

/// Pre-parsed request target shared across all candidate rules during a single
/// `RuleEngine::match_request` pass. Avoids re-parsing the URL with
/// `url::Url::parse` once per rule.
pub(crate) struct MatchTarget<'a> {
    pub url: &'a str,
    pub scheme: &'a str,
    pub authority: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub path_and_query: &'a str,
}

impl<'a> MatchTarget<'a> {
    #[inline]
    fn url_without_query(&self) -> &'a str {
        match self.url.find(['?', '#']) {
            Some(idx) => &self.url[..idx],
            None => self.url,
        }
    }
}

impl Pattern {
    /// Check if this pattern matches a URL
    pub fn matches(&self, url: &str) -> bool {
        self.match_with_remainder(url, 0).matched
    }

    /// Match pattern using pre-parsed URL components (fast path used by `RuleEngine`).
    pub(crate) fn match_with_target(&self, target: &MatchTarget<'_>) -> PatternMatchResult {
        let no_match = PatternMatchResult {
            matched: false,
            remaining_path: String::new(),
        };

        match self {
            Pattern::Exact(s) => {
                // Without a scheme (`$a.com/x`) the rest has to be equal
                let equals = |url: &str| match url.split_once("://") {
                    Some((_, rest)) if !s.contains("://") => rest == s,
                    _ => url == s,
                };
                if equals(target.url) || equals(target.url_without_query()) {
                    PatternMatchResult {
                        matched: true,
                        remaining_path: exact_remaining(s, target.query),
                    }
                } else {
                    no_match
                }
            }
            Pattern::Wildcard(pattern) => {
                if whistle_wildcard_match(pattern, target.url) {
                    PatternMatchResult {
                        matched: true,
                        remaining_path: wildcard_remaining(pattern, target.path_and_query),
                    }
                } else {
                    no_match
                }
            }
            Pattern::Regex(re) => PatternMatchResult {
                matched: re.is_match(target.url),
                remaining_path: String::new(),
            },
            Pattern::PathPrefix(prefix) => {
                if target.path.starts_with(prefix.as_str()) {
                    let rest = &target.path[prefix.len()..];
                    if rest.is_empty()
                        || is_path_separator(rest.as_bytes()[0])
                        || prefix.ends_with('/')
                    {
                        let remaining = match target.query {
                            Some(q) => format!("{rest}?{q}"),
                            None => rest.to_string(),
                        };
                        PatternMatchResult {
                            matched: true,
                            remaining_path: remaining,
                        }
                    } else {
                        no_match
                    }
                } else {
                    no_match
                }
            }
            Pattern::All => PatternMatchResult {
                matched: true,
                remaining_path: target.path_and_query.to_string(),
            },
            Pattern::Domain(domain) => {
                if domain_matches(target.host, domain) {
                    PatternMatchResult {
                        matched: true,
                        remaining_path: target.path_and_query.to_string(),
                    }
                } else {
                    no_match
                }
            }
            Pattern::Url {
                protocol,
                host,
                path: pattern_path,
            } => Self::match_url_parts(
                target.scheme,
                target.host,
                target.authority,
                target.path,
                target.query,
                target.path_and_query,
                protocol.as_deref(),
                host,
                pattern_path.as_deref(),
            ),
            Pattern::Port(expected_port) => {
                if target.port == *expected_port {
                    PatternMatchResult {
                        matched: true,
                        remaining_path: target.path_and_query.to_string(),
                    }
                } else {
                    no_match
                }
            }
            Pattern::NoSchema {
                host,
                path: pattern_path,
            } => Self::match_url_parts(
                target.scheme,
                target.host,
                target.authority,
                target.path,
                target.query,
                target.path_and_query,
                None,
                host,
                pattern_path.as_deref(),
            ),
        }
    }

    /// Match pattern and return remaining path for whistle-compatible path forwarding
    ///
    /// `port` is needed for Pattern::Port matching
    pub fn match_with_remainder(&self, url: &str, port: u16) -> PatternMatchResult {
        let Ok(parsed) = url::Url::parse(url) else {
            return PatternMatchResult {
                matched: matches!(self, Pattern::All) || matches!(self, Pattern::Exact(s) if s == url),
                remaining_path: String::new(),
            };
        };
        let path = parsed.path();
        let path_and_query = match parsed.query() {
            Some(q) => std::borrow::Cow::Owned(format!("{path}?{q}")),
            None => std::borrow::Cow::Borrowed(path),
        };
        self.match_with_target(&MatchTarget {
            url,
            scheme: parsed.scheme(),
            authority: &parsed[url::Position::BeforeHost..url::Position::AfterPort],
            host: parsed.host_str().unwrap_or(""),
            port,
            path,
            query: parsed.query(),
            path_and_query: &path_and_query,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn match_url_parts(
        scheme: &str,
        url_host: &str,
        url_authority: &str,
        url_path: &str,
        query: Option<&str>,
        path_and_query: &str,
        expected_protocol: Option<&str>,
        expected_host: &str,
        expected_path: Option<&str>,
    ) -> PatternMatchResult {
        let no_match = PatternMatchResult {
            matched: false,
            remaining_path: String::new(),
        };

        // Check protocol
        if let Some(proto) = expected_protocol {
            if scheme != proto {
                return no_match;
            }
        }

        // Check host (exact or wildcard)
        if url_host != expected_host
            && url_authority != expected_host
            && !wildcard_match(expected_host, url_host)
            && !wildcard_match(expected_host, url_authority)
            && !matches_explicit_default_port(scheme, url_host, url_authority, expected_host)
        {
            return no_match;
        }

        // A query in the pattern has to match too (as a prefix of the request
        // query), otherwise `/api?type=1` and `/api?type=2` are the same rule.
        if let Some((pattern_path, pattern_query)) = expected_path.and_then(|p| p.split_once('?')) {
            let pattern_path = if pattern_path.is_empty() { "/" } else { pattern_path };
            return match query.unwrap_or("").strip_prefix(pattern_query) {
                Some(rest) if url_path == pattern_path => {
                    let rest = rest.trim_start_matches('&');
                    PatternMatchResult {
                        matched: true,
                        remaining_path: if rest.is_empty() {
                            String::new()
                        } else {
                            format!("?{rest}")
                        },
                    }
                }
                _ => no_match,
            };
        }

        if let Some(p) = expected_path {
            // Pattern has a path — prefix matching with whistle boundary check (zero allocations)
            let matched_prefix = if url_path == p {
                true
            } else if url_path.starts_with(p) {
                p.ends_with('/') || is_path_separator(url_path.as_bytes()[p.len()])
            } else {
                p.ends_with('/') && url_path.len() + 1 == p.len() && p.starts_with(url_path)
            };

            if matched_prefix {
                let remaining = if url_path.len() > p.len() {
                    url_path[p.len()..].trim_start_matches('/')
                } else {
                    ""
                };
                let remaining = match (remaining.is_empty(), query) {
                    (true, None) => String::new(),
                    (true, Some(q)) => format!("?{q}"),
                    (false, None) => format!("/{remaining}"),
                    (false, Some(q)) => format!("/{remaining}?{q}"),
                };
                PatternMatchResult {
                    matched: true,
                    remaining_path: remaining,
                }
            } else {
                no_match
            }
        } else {
            // No path in pattern — match host only, keep full path
            PatternMatchResult {
                matched: true,
                remaining_path: path_and_query.to_string(),
            }
        }
    }

    /// Check if pattern matches host (fallback for host-only matching)
    pub fn matches_host(&self, host: &str) -> bool {
        match self {
            Pattern::Exact(s) => {
                !s.contains("://") && !s.contains('/') && host.eq_ignore_ascii_case(s)
            }
            Pattern::Wildcard(pattern) => wildcard_match(pattern, host),
            Pattern::Regex(re) => re.is_match(host),
            Pattern::PathPrefix(_) => false,
            Pattern::All => true,
            Pattern::Domain(domain) => domain_matches(host, domain),
            Pattern::Url {
                host: pattern_host,
                path,
                ..
            } => {
                if path.is_some() {
                    return false;
                }
                host == pattern_host || wildcard_match(pattern_host, host)
            }
            Pattern::Port(_) => false,
            Pattern::NoSchema {
                host: pattern_host,
                path,
                ..
            } => {
                if path.is_some() {
                    return false;
                }
                host == pattern_host || wildcard_match(pattern_host, host)
            }
        }
    }
}

/// `example.com:443` also matches https traffic whose authority omits the
/// default port (and `:80` the http equivalent).
fn matches_explicit_default_port(
    scheme: &str,
    url_host: &str,
    url_authority: &str,
    expected: &str,
) -> bool {
    if url_authority != url_host {
        return false;
    }
    let default_port = match scheme {
        "https" | "wss" => ":443",
        _ => ":80",
    };
    expected.strip_suffix(default_port).is_some_and(|expected_host| {
        url_host == expected_host || wildcard_match(expected_host, url_host)
    })
}

/// Whistle appends the request query to an exact match unless the pattern
/// already pinned one.
fn exact_remaining(pattern: &str, query: Option<&str>) -> String {
    match query {
        Some(q) if !pattern.contains('?') => format!("?{q}"),
        _ => String::new(),
    }
}

/// The part of the request path a wildcard pattern leaves unmatched: everything
/// after the literal path that precedes the first `*`.
///
/// - `*.example.com` + `/a/b?x=1` → `/a/b?x=1`
/// - `*.example.com/api/*` + `/api/b?x=1` → `/b?x=1`
pub(crate) fn wildcard_remaining(pattern: &str, path_and_query: &str) -> String {
    let (_, _, path, _) = split_wildcard_pattern(pattern);
    let literal = path
        .map(|p| p.split('*').next().unwrap_or(""))
        .unwrap_or("");
    let rest = path_and_query
        .strip_prefix(literal)
        .unwrap_or(path_and_query);
    if rest.is_empty() || rest.starts_with(['/', '?']) {
        rest.to_string()
    } else {
        format!("/{rest}")
    }
}

/// Split a wildcard pattern into `(scheme, host, path, query)`. A `?` only
/// starts a query after a path or when it introduces `key=value`; otherwise it
/// is the single-character glob.
fn split_wildcard_pattern(pattern: &str) -> (Option<&str>, &str, Option<&str>, Option<&str>) {
    let (scheme, rest) = match pattern.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None => (None, pattern.strip_prefix("//").unwrap_or(pattern)),
    };
    let query_start = rest.find('?').filter(|&idx| {
        rest[..idx].contains('/') || rest[idx + 1..].contains('=')
    });
    let (host_path, query) = match query_start {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    match host_path.find('/') {
        Some(idx) => (scheme, &host_path[..idx], Some(&host_path[idx..]), query),
        None => (scheme, host_path, None, query),
    }
}

/// Check if a byte is a path separator (whistle: `/`, `?`, `\`)
#[inline]
fn is_path_separator(b: u8) -> bool {
    b == b'/' || b == b'?' || b == b'\\'
}

/// Simple wildcard matching (basic `*` and `?`) using O(N + M) two-pointer
/// iterative glob matching. Zero heap allocations for ASCII inputs and
/// immune to exponential backtracking on multi-`*` patterns.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return wildcard_match_slice(pattern.as_bytes(), text.as_bytes(), b'*', b'?');
    }
    let pattern_chars: Vec<char> = pattern.chars().collect();
    let text_chars: Vec<char> = text.chars().collect();
    wildcard_match_slice(&pattern_chars, &text_chars, '*', '?')
}

#[inline]
fn wildcard_match_slice<T: PartialEq + Copy>(
    pattern: &[T],
    text: &[T],
    star: T,
    question: T,
) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == question || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == star {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < pattern.len() && pattern[pi] == star {
        pi += 1;
    }

    pi == pattern.len()
}

/// Global bounded cache for compiled regexes used by rule filters, whistle
/// multi-star wildcards, and replace actions. Cloning a `Regex` is an O(1)
/// `Arc` increment inside the `regex` crate.
pub(crate) fn cached_regex(pattern: &str) -> Option<Regex> {
    static CACHE: OnceLock<Cache<String, Option<Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Cache::builder().max_capacity(2048).build());
    if let Some(existing) = cache.get(pattern) {
        return existing;
    }
    let compiled = Regex::new(pattern).ok();
    cache.insert(pattern.to_string(), compiled.clone());
    compiled
}

pub(crate) fn cached_replace_regex(pattern: &str) -> Option<Regex> {
    if pattern.starts_with('/') {
        if let Some(converted) = parse_regex_with_flags(pattern) {
            return cached_regex(&converted);
        }
    }
    cached_regex(pattern)
}

/// Whistle-compatible wildcard matching for URL patterns.
/// Compiles a whistle wildcard URL pattern to a cached regex and matches.
///
/// Whistle wildcard semantics:
/// - Domain: `*` = single segment `[^/?.]*`, `**` = any non-/? chars `[^/?]*`, `***` with `.` = optional subdomain
/// - Path: `*` = single segment `[^?/]*`, `**` = any path `[^?]*`, `***` = anything `.*`
/// - Query: `*` = single param `[^&]*`, `**` = rest `.*`
fn whistle_wildcard_match(pattern: &str, text: &str) -> bool {
    // Without multi-star sequences plain glob matching per URL part is enough
    // and avoids the regex cache.
    if !pattern.contains("**") {
        return single_star_match(pattern, text);
    }

    static WILDCARD_CACHE: OnceLock<Cache<String, Option<Regex>>> = OnceLock::new();
    let cache = WILDCARD_CACHE.get_or_init(|| Cache::builder().max_capacity(1024).build());
    let compiled = if let Some(existing) = cache.get(pattern) {
        existing
    } else {
        let re = compile_whistle_wildcard(pattern);
        cache.insert(pattern.to_string(), re.clone());
        re
    };

    if let Some(re) = compiled {
        re.is_match(text)
    } else {
        wildcard_match(pattern, text)
    }
}

/// Match a pattern that only uses `*`/`?` globs, one URL part at a time, so a
/// host glob can never swallow the path and a path is a prefix like in every
/// other pattern type.
fn single_star_match(pattern: &str, url: &str) -> bool {
    let (scheme, host, path, query) = split_wildcard_pattern(pattern);
    let (url_scheme, rest) = url.split_once("://").unwrap_or(("", url));
    if scheme.is_some_and(|s| !wildcard_match(s, url_scheme)) {
        return false;
    }

    let rest = rest.split('#').next().unwrap_or(rest);
    let (host_path, url_query) = match rest.split_once('?') {
        Some((host_path, q)) => (host_path, Some(q)),
        None => (rest, None),
    };
    let (authority, url_path) = match host_path.find('/') {
        Some(idx) => (&host_path[..idx], &host_path[idx..]),
        None => (host_path, "/"),
    };
    let bare_host = match authority.rsplit_once(':') {
        Some((h, port)) if !h.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => authority,
    };
    let host = host.to_ascii_lowercase();
    if !host.is_empty() && !wildcard_match(&host, authority) && !wildcard_match(&host, bare_host) {
        return false;
    }

    let path_matches = match path {
        None => query.is_none() || url_path == "/",
        // With a query the path itself has to match completely.
        Some(p) if query.is_some() => wildcard_match(p, url_path),
        Some(p) => {
            wildcard_match(p, url_path)
                || (p.ends_with('/') && wildcard_match(&format!("{p}*"), url_path))
                || wildcard_match(&format!("{p}/*"), url_path)
        }
    };
    path_matches
        && query.is_none_or(|q| {
            let url_query = url_query.unwrap_or("");
            wildcard_match(q, url_query) || wildcard_match(&format!("{q}&*"), url_query)
        })
}

/// Values for `$1`…`$9` (index 0 is the whole match) that a rule value can
/// refer to: regex groups, or the text covered by each `*` of a wildcard.
pub(crate) fn pattern_captures(pattern: &Pattern, url: &str) -> Vec<String> {
    let re = match pattern {
        Pattern::Regex(re) => Some(re.clone()),
        Pattern::Wildcard(p) => {
            let (scheme, host, path, query) = split_wildcard_pattern(p);
            let mut expr = String::from("(?i)^");
            expr.push_str(&match scheme {
                Some(scheme) => glob_to_regex(scheme, "([a-z]*)"),
                None => "[a-z]+".to_string(),
            });
            expr.push_str("://");
            if host.is_empty() {
                expr.push_str("[^/?]*");
            } else {
                expr.push_str(&glob_to_regex(host, "([^/?]*)"));
            }
            if !host.contains(':') {
                expr.push_str("(?::\\d+)?");
            }
            if let Some(path) = path {
                expr.push_str(&glob_to_regex(path, "([^?]*)"));
            }
            if let Some(query) = query {
                expr.push_str("\\?");
                expr.push_str(&glob_to_regex(query, "(.*)"));
            }
            cached_regex(&expr)
        }
        _ => None,
    };
    re.and_then(|re| {
        re.captures(url).map(|caps| {
            caps.iter()
                .map(|m| m.map(|m| m.as_str().to_string()).unwrap_or_default())
                .collect()
        })
    })
    .unwrap_or_default()
}

/// Escape `glob` for use in a regex, replacing every run of `*` with `star`.
fn glob_to_regex(glob: &str, star: &str) -> String {
    let mut out = String::new();
    let mut rest = glob;
    while let Some(idx) = rest.find('*') {
        out.push_str(&regex::escape(&rest[..idx]));
        out.push_str(star);
        rest = rest[idx..].trim_start_matches('*');
    }
    out.push_str(&regex::escape(rest));
    out
}

/// Compile a whistle wildcard pattern to a Regex
pub(crate) fn compile_whistle_wildcard(pattern: &str) -> Option<Regex> {
    let (scheme, domain, path, query) = split_wildcard_pattern(pattern);

    let mut regex = String::from("^");

    // Protocol part
    match scheme {
        None => regex.push_str("[a-z]+://"),
        Some(scheme) => regex.push_str(&regex::escape(&format!("{scheme}://"))),
    }

    // Domain part — whistle domain wildcard rules. A pattern that starts with
    // `/` has no domain and applies to every host.
    if domain.is_empty() {
        regex.push_str("[^/?]*");
    } else {
        regex.push_str(&domain_to_regexp(&domain.to_ascii_lowercase()));
    }
    if !domain.contains(':') {
        regex.push_str("(?::\\d+)?");
    }

    // Path part
    if let Some(p) = path {
        let path_regex = path_to_regexp(p);
        regex.push_str(&path_regex);
    }

    // Query part
    if let Some(q) = query {
        regex.push_str("\\?");
        let query_regex = query_to_regexp(q);
        regex.push_str(&query_regex);
    }

    Regex::new(&regex).ok()
}

/// Convert whistle domain wildcards to regex
/// `*` → `[^/?.]*` (single segment)
/// `**` → `[^/?]*` (any non-slash chars)
/// `***.` → `(?:[^/?]*\\.)?` (optional subdomain)
fn domain_to_regexp(domain: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = domain.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        if chars[i] == '*' {
            let star_count = chars[i..].iter().take_while(|&&c| c == '*').count();
            i += star_count;
            if star_count >= 3 && i < len && chars[i] == '.' {
                // ***. → optional subdomain
                result.push_str("(?:[^/?]*\\.)?");
                i += 1; // skip the dot
            } else if star_count >= 2 {
                // ** → any non-slash chars
                result.push_str("[^/?]*");
            } else {
                // * → single segment (no dots)
                result.push_str("[^/?.]*");
            }
        } else {
            result.push_str(&regex::escape(&chars[i].to_string()));
            i += 1;
        }
    }

    result
}

/// Convert whistle path wildcards to regex
/// `*` → `[^?/]*` (single segment)
/// `**` → `[^?]*` (any path)
/// `***` → `.*` (anything including query)
fn path_to_regexp(path: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = path.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        if chars[i] == '*' {
            let star_count = chars[i..].iter().take_while(|&&c| c == '*').count();
            i += star_count;
            if star_count >= 3 {
                result.push_str(".*");
            } else if star_count >= 2 {
                result.push_str("[^?]*");
            } else {
                result.push_str("[^?/]*");
            }
        } else {
            result.push_str(&regex::escape(&chars[i].to_string()));
            i += 1;
        }
    }

    result
}

/// Convert whistle query wildcards to regex
/// `*` → `[^&]*` (single param)
/// `**` → `.*` (rest of query)
fn query_to_regexp(query: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = query.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        if chars[i] == '*' {
            let star_count = chars[i..].iter().take_while(|&&c| c == '*').count();
            i += star_count;
            if star_count >= 2 {
                result.push_str(".*");
            } else {
                result.push_str("[^&]*");
            }
        } else {
            result.push_str(&regex::escape(&chars[i].to_string()));
            i += 1;
        }
    }

    result
}

/// Check whether a `/body/flags` token is a valid delimited regex literal
/// (no unescaped `/` outside `[...]` in `body`, and only valid flags).
pub fn is_delimited_regex(pattern: &str) -> bool {
    parse_regex_with_flags(pattern).is_some()
}

fn unescape_regex_slashes(regex_body: &str) -> Option<String> {
    let mut out = String::with_capacity(regex_body.len());
    let mut chars = regex_body.chars().peekable();
    let mut in_char_class = false;
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('/') => out.push('/'),
                Some(next) => {
                    out.push('\\');
                    out.push(next);
                }
                None => return None,
            }
            continue;
        }
        if ch == '[' && !in_char_class {
            in_char_class = true;
            out.push(ch);
        } else if ch == ']' && in_char_class {
            in_char_class = false;
            out.push(ch);
        } else if ch == '/' && !in_char_class {
            // Unescaped `/` inside `/.../` means this is a URL path, not a regex literal.
            return None;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

/// Parse a whistle-style regex pattern like `/regex/flags` and return the Rust regex string.
/// Whistle supports flags: i (case-insensitive), u (unicode, default in Rust).
/// We also support m (multiline) and s (dotall) for extended compat.
pub fn parse_regex_with_flags(pattern: &str) -> Option<String> {
    if !pattern.starts_with('/') || pattern.len() < 3 {
        return None;
    }

    // Find the last '/' that closes the regex
    let body_start = 1;
    if let Some(last_slash) = pattern[body_start..].rfind('/') {
        let last_slash = last_slash + body_start;
        if last_slash > body_start {
            let regex_body = &pattern[body_start..last_slash];
            let flags_str = &pattern[last_slash + 1..];

            if regex_body.is_empty() {
                return None;
            }

            // Convert flags to Rust inline flags; reject non-flag suffixes
            let mut inline_flags = String::new();
            for ch in flags_str.chars() {
                match ch {
                    'i' => {
                        if !inline_flags.contains('i') {
                            inline_flags.push('i');
                        }
                    }
                    'm' => {
                        if !inline_flags.contains('m') {
                            inline_flags.push('m');
                        }
                    }
                    's' => {
                        if !inline_flags.contains('s') {
                            inline_flags.push('s');
                        }
                    }
                    'u' | 'g' => {} // u is default in Rust, g not meaningful
                    _ => return None,
                }
            }

            let unescaped_body = unescape_regex_slashes(regex_body)?;

            if inline_flags.is_empty() {
                return Some(unescaped_body);
            } else {
                return Some(format!("(?{}){}", inline_flags, unescaped_body));
            }
        }
    }

    None
}

#[derive(Clone)]
enum CachedFilterPattern {
    Regex(Regex),
    Literal,
}

/// Match pattern against text, supporting both substring and regex.
/// Used by includeFilter/excludeFilter and filter:// patterns.
/// Compiled regexes are cached globally so hot-path filter evaluation never
/// recompiles the same regex on every request.
pub fn pattern_matches(pattern: &str, text: &str) -> bool {
    // Fast path for plain literal substrings (skip cache lookup completely)
    let looks_like_regex = pattern.starts_with('/')
        || pattern.starts_with('^')
        || pattern.contains(".*")
        || pattern.ends_with('$');
    if !looks_like_regex {
        return if pattern.contains('*') {
            whistle_wildcard_match(pattern, text)
        } else {
            text.contains(pattern)
        };
    }

    static FILTER_CACHE: OnceLock<Cache<String, CachedFilterPattern>> = OnceLock::new();
    let cache = FILTER_CACHE.get_or_init(|| Cache::builder().max_capacity(2048).build());

    let entry = if let Some(existing) = cache.get(pattern) {
        existing
    } else {
        let compiled = compile_filter_pattern(pattern);
        cache.insert(pattern.to_string(), compiled.clone());
        compiled
    };

    match entry {
        CachedFilterPattern::Regex(re) => re.is_match(text),
        CachedFilterPattern::Literal => text.contains(pattern),
    }
}

fn compile_filter_pattern(pattern: &str) -> CachedFilterPattern {
    // Try whistle-style /regex/flags format first
    if pattern.starts_with('/') {
        if let Some(regex_str) = parse_regex_with_flags(pattern) {
            if let Ok(re) = Regex::new(&regex_str) {
                return CachedFilterPattern::Regex(re);
            }
        }
        // Fallback: try treating content (minus outer slashes) as regex
        let trimmed = pattern.trim_matches('/');
        if !trimmed.is_empty() {
            if let Ok(re) = Regex::new(trimmed) {
                return CachedFilterPattern::Regex(re);
            }
        }
    }

    // Try as regex if it looks like a regex pattern
    if pattern.starts_with('^') || pattern.contains(".*") || pattern.ends_with('$') {
        if let Ok(re) = Regex::new(pattern) {
            return CachedFilterPattern::Regex(re);
        }
    }

    CachedFilterPattern::Literal
}

/// Action to perform when a rule matches (whistle compatible)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RuleAction {
    // === HOST/REDIRECT ACTIONS ===
    /// Redirect to a different host (host://)
    Host { target: String },

    /// Serve a local file (file://)
    File { path: PathBuf },

    /// HTTP redirect (redirect://, 301://, 302://)
    Redirect { url: String, status: u16 },

    /// Return a specific status code without contacting upstream (statusCode://)
    StatusCode { code: u16 },

    /// Change the status of the upstream response (replaceStatus://)
    ReplaceStatus { code: u16 },

    // === REQUEST MODIFICATIONS ===
    /// Modify request headers (reqHeaders://)
    RequestHeaders { modifications: HeaderModifications },

    /// Replace request body (reqBody://)
    RequestBody { content: BodyContent },

    /// Modify URL query parameters (urlParams://)
    UrlParams {
        modifications: UrlParamModifications,
    },

    /// Merge fields into a JSON/form request body (params:// / reqMerge://)
    RequestMerge { content: BodyContent },

    /// Replace URL path (pathReplace:// / urlReplace://)
    PathReplace {
        pattern: String,
        replacement: String,
    },

    /// Change HTTP method (method://)
    Method { method: String },

    /// Set request content type (reqType://)
    RequestType { content_type: String },

    /// Set request charset (reqCharset://)
    RequestCharset { charset: String },

    /// Set User-Agent header (ua://)
    UserAgent { value: String },

    /// Set Referer header (referer://)
    Referer { value: String },

    /// Set authentication (auth://)
    Auth { username: String, password: String },

    /// Set request cookies (reqCookies://)
    RequestCookies {
        cookies: HashMap<String, String>,
        /// `{name}` holding the cookie list, resolved per request.
        #[serde(default)]
        value_ref: Option<String>,
    },

    /// Set X-Forwarded-For (forwardedFor://)
    ForwardedFor { value: String },

    // === RESPONSE MODIFICATIONS ===
    /// Modify response headers (resHeaders://)
    ResponseHeaders { modifications: HeaderModifications },

    /// Replace response body (resBody://)
    ResponseBody { content: BodyContent },

    /// Merge fields into a JSON/JSONP/form response body (resMerge://)
    ResponseMerge { content: BodyContent },

    /// Replace with HTML body (htmlBody://)
    HtmlBody { content: String },

    /// Replace with CSS body (cssBody://)
    CssBody { content: String },

    /// Replace with JS body (jsBody://)
    JsBody { content: String },

    /// String replacement in response (resReplace://)
    ResponseReplace {
        pattern: String,
        replacement: String,
        regex: bool,
    },

    /// String replacement in request (reqReplace://)
    RequestReplace {
        pattern: String,
        replacement: String,
        regex: bool,
    },

    /// Set response cookies (resCookies://)
    ResponseCookies {
        cookies: HashMap<String, CookieOptions>,
        /// `{name}` holding the cookie list, resolved per request.
        #[serde(default)]
        value_ref: Option<String>,
    },

    /// Set response content type (resType://)
    ResponseType { content_type: String },

    /// Set response charset (resCharset://)
    ResponseCharset { charset: String },

    /// Set attachment header (attachment:// / download://)
    Attachment { filename: Option<String> },

    /// Configure response caching (cache://)
    Cache { policy: String },

    // === INJECTION ACTIONS ===
    /// Append to HTML (htmlAppend:// / html://)
    HtmlAppend { content: String },

    /// Prepend to HTML (htmlPrepend://)
    HtmlPrepend { content: String },

    /// Append JavaScript (jsAppend:// / js://)
    JsAppend { content: String },

    /// Prepend JavaScript (jsPrepend://)
    JsPrepend { content: String },

    /// Append CSS (cssAppend:// / css://)
    CssAppend { content: String },

    /// Prepend CSS (cssPrepend://)
    CssPrepend { content: String },

    // === CORS ACTIONS ===
    /// Set request CORS headers (reqCors://)
    RequestCors {
        origin: Option<String>,
        credentials: bool,
    },

    /// Set response CORS headers (resCors://)
    ResponseCors {
        origin: Option<String>,
        methods: Option<String>,
        headers: Option<String>,
        credentials: bool,
        max_age: Option<u64>,
    },

    // === PERFORMANCE ACTIONS ===
    /// Add delay to request/response (reqDelay://, resDelay://)
    Delay {
        request_ms: Option<u64>,
        response_ms: Option<u64>,
    },

    /// Throttle speed (reqSpeed://, resSpeed://, speed://)
    Speed {
        request_kbps: Option<u64>,
        response_kbps: Option<u64>,
    },

    // === DEBUGGING/CONTROL ===
    /// Enable debugging for this request (debug://)
    Debug { name: String },

    /// Forward to plugin (plugin://)
    Plugin {
        name: String,
        config: serde_json::Value,
    },

    /// Log request (log://)
    Log { message: Option<String> },

    /// Ignore/skip rule processing (ignore:// / skip:// / filter://)
    Ignore,

    /// Enable specific features (enable://)
    Enable { features: Vec<String> },

    /// Disable specific features (disable://)
    Disable { features: Vec<String> },

    /// Known whistle protocol that PostGate parses but cannot faithfully apply.
    /// Keeping this as an action lets the UI warn instead of silently dropping it.
    Unsupported { protocol: String, value: String },

    // === PROXY CONFIGURATION ===
    /// Use HTTP proxy (proxy://, http-proxy://)
    HttpProxy {
        host: String,
        port: u16,
        auth: Option<ProxyAuth>,
    },

    /// Use HTTPS proxy (https-proxy://)
    HttpsProxy {
        host: String,
        port: u16,
        auth: Option<ProxyAuth>,
    },

    /// Use SOCKS proxy (socks://)
    SocksProxy {
        host: String,
        port: u16,
        version: u8,
        auth: Option<ProxyAuth>,
    },

    // === ADDITIONAL WHISTLE ACTIONS ===
    /// JSON body response (jsonBody://)
    JsonBody { value: serde_json::Value },

    /// Request timeout in milliseconds (timeout://)
    Timeout { ms: u64 },

    /// Delete specific headers (delete://)
    DeleteHeaders { headers: Vec<String> },

    /// Echo request back as response (echo://)
    Echo,

    /// Mock response from file (mock://)
    Mock { path: PathBuf },

    /// Replace content in HTML (htmlReplace://)
    HtmlReplace {
        pattern: String,
        replacement: String,
        regex: bool,
    },

    /// Replace content in JavaScript (jsReplace://)
    JsReplace {
        pattern: String,
        replacement: String,
        regex: bool,
    },

    /// Replace content in CSS (cssReplace://)
    CssReplace {
        pattern: String,
        replacement: String,
        regex: bool,
    },

    /// Prepend to request body (reqPrepend://)
    RequestPrepend { content: String },

    /// Append to request body (reqAppend://)
    RequestAppend { content: String },

    /// Prepend to response body (resPrepend://)
    ResponsePrepend { content: String },

    /// Append to response body (resAppend://)
    ResponseAppend { content: String },

    /// Write the request body to a local file (reqWrite:// / reqWriteRaw://)
    RequestWrite { path: String, raw: bool },

    /// Write the response body to a local file (resWrite:// / resWriteRaw://)
    ResponseWrite { path: String, raw: bool },

    /// Set x-whistle-response-for (responseFor://)
    ResponseFor { value: String },
}

impl RuleAction {
    /// Whether this action has any effect during the response stage.
    pub fn is_response_action(&self) -> bool {
        match self {
            RuleAction::ResponseHeaders { .. }
            | RuleAction::ResponseBody { .. }
            | RuleAction::ResponseMerge { .. }
            | RuleAction::ResponseReplace { .. }
            | RuleAction::ResponseCookies { .. }
            | RuleAction::ResponseType { .. }
            | RuleAction::ResponseCharset { .. }
            | RuleAction::Attachment { .. }
            | RuleAction::Cache { .. }
            | RuleAction::ResponseCors { .. }
            | RuleAction::StatusCode { .. }
            | RuleAction::ReplaceStatus { .. }
            | RuleAction::HtmlBody { .. }
            | RuleAction::JsBody { .. }
            | RuleAction::CssBody { .. }
            | RuleAction::HtmlAppend { .. }
            | RuleAction::HtmlPrepend { .. }
            | RuleAction::JsAppend { .. }
            | RuleAction::JsPrepend { .. }
            | RuleAction::CssAppend { .. }
            | RuleAction::CssPrepend { .. }
            | RuleAction::ResponsePrepend { .. }
            | RuleAction::ResponseAppend { .. }
            | RuleAction::ResponseWrite { .. }
            | RuleAction::ResponseFor { .. }
            | RuleAction::Debug { .. }
            | RuleAction::JsonBody { .. }
            | RuleAction::DeleteHeaders { .. }
            | RuleAction::Echo
            | RuleAction::Mock { .. }
            | RuleAction::HtmlReplace { .. }
            | RuleAction::JsReplace { .. }
            | RuleAction::CssReplace { .. }
            | RuleAction::Plugin { .. }
            | RuleAction::Log { .. } => true,
            RuleAction::Delay { response_ms, .. } => response_ms.is_some(),
            RuleAction::Speed { response_kbps, .. } => response_kbps.is_some(),
            _ => false,
        }
    }
}

/// Proxy authentication
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyAuth {
    pub username: String,
    pub password: String,
}

/// URL parameter modifications
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UrlParamModifications {
    pub set: HashMap<String, String>,
    pub remove: Vec<String>,
    pub append: HashMap<String, String>,
    #[serde(default)]
    pub value_refs: Vec<String>,
}

/// Header modifications
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HeaderModifications {
    pub set: HashMap<String, String>,
    pub remove: Vec<String>,
    pub append: HashMap<String, String>,
    #[serde(default)]
    pub value_refs: Vec<String>,
}

/// Cookie options for response cookies
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieOptions {
    pub value: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub max_age: Option<u64>,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default)]
    pub same_site: Option<String>,
}

/// Body content for replacement
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum BodyContent {
    Text {
        content: String,
        content_type: String,
    },
    Json {
        value: serde_json::Value,
    },
    File {
        path: PathBuf,
    },
    Base64 {
        data: String,
    },
    Empty,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wildcard_match() {
        assert!(wildcard_match("*.example.com", "api.example.com"));
        assert!(wildcard_match("*.example.com", "www.example.com"));
        assert!(!wildcard_match("*.example.com", "example.com"));
        assert!(wildcard_match("example.*", "example.com"));
        assert!(wildcard_match("example.*", "example.org"));
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("test?", "test1"));
        assert!(!wildcard_match("test?", "test12"));
        // Multi-star worst-case backtracking input (must finish in linear time)
        let pathological_text = "a".repeat(64);
        assert!(!wildcard_match(
            "a*a*a*a*a*a*a*a*a*a*b",
            &pathological_text
        ));
        assert!(wildcard_match("*.测试.com", "sub.测试.com"));
    }

    #[test]
    fn test_pattern_matches_fn() {
        // Test regex with flags
        assert!(pattern_matches("/api/i", "https://example.com/API/users"));
        assert!(pattern_matches("/api/i", "https://example.com/api/users"));

        // Test plain regex
        assert!(pattern_matches(
            "^https://.*\\.example\\.com",
            "https://api.example.com/test"
        ));

        // Test substring
        assert!(pattern_matches("/api", "https://example.com/api/users"));
        assert!(!pattern_matches("/api", "https://example.com/other"));
    }

    #[test]
    fn test_path_prefix_starts_with() {
        let prefix = Pattern::PathPrefix("/api".to_string());
        // Should match: starts with /api + separator boundary
        assert!(prefix.matches("https://example.com/api/users"));
        assert!(prefix.matches("https://example.com/api?q=1"));
        assert!(prefix.matches("https://example.com/api"));
        // Should NOT match: /api-v2 (no separator boundary)
        assert!(!prefix.matches("https://example.com/api-v2"));
        // Should NOT match: /v1/api (doesn't start with /api)
        assert!(!prefix.matches("https://example.com/v1/api"));
    }

    #[test]
    fn test_exact_pattern() {
        let exact = Pattern::Exact("https://example.com/api".to_string());
        assert!(exact.matches("https://example.com/api"));
        // Whistle: exact also matches with query stripped
        assert!(exact.matches("https://example.com/api?q=1"));
        assert!(!exact.matches("https://example.com/api/v2"));

        let exact_port = Pattern::Exact("https://example.com:8443/api".to_string());
        assert!(exact_port.matches("https://example.com:8443/api?q=1"));
        assert!(!exact_port.matches("https://example.com/api?q=1"));
    }

    #[test]
    fn test_domain_pattern() {
        let domain = Pattern::Domain("example.com".to_string());
        assert!(domain.matches_host("example.com"));
        assert!(domain.matches_host("api.example.com"));
        assert!(!domain.matches_host("example.org"));
    }

    #[test]
    fn test_port_pattern() {
        let port = Pattern::Port(8080);
        assert!(
            port.match_with_remainder("https://example.com/path", 8080)
                .matched
        );
        assert!(
            !port
                .match_with_remainder("https://example.com/path", 443)
                .matched
        );
    }

    #[test]
    fn test_url_pattern_boundary_check() {
        let pattern = Pattern::Url {
            protocol: Some("https".to_string()),
            host: "example.com".to_string(),
            path: Some("/api".to_string()),
        };
        // /api/users — boundary char is /
        assert!(
            pattern
                .match_with_remainder("https://example.com/api/users", 443)
                .matched
        );
        // /api?q=1 — boundary char is ?
        assert!(
            pattern
                .match_with_remainder("https://example.com/api?q=1", 443)
                .matched
        );
        // /api-v2 — boundary char is - (not a separator)
        assert!(
            !pattern
                .match_with_remainder("https://example.com/api-v2", 443)
                .matched
        );
    }

    #[test]
    fn test_no_schema_pattern() {
        let ns = Pattern::NoSchema {
            host: "example.com".to_string(),
            path: Some("/api".to_string()),
        };
        // Should match any protocol
        assert!(
            ns.match_with_remainder("https://example.com/api/users", 443)
                .matched
        );
        assert!(
            ns.match_with_remainder("http://example.com/api/users", 80)
                .matched
        );
    }

    #[test]
    fn test_rule_filters() {
        let filters = RuleFilters {
            methods: vec!["GET".to_string(), "POST".to_string()],
            protocols: vec!["https".to_string()],
            ..Default::default()
        };

        let headers = HashMap::new();
        assert!(filters.matches("GET", "https", 443, &headers, "https://example.com"));
        assert!(filters.matches("POST", "https", 443, &headers, "https://example.com"));
        assert!(!filters.matches("DELETE", "https", 443, &headers, "https://example.com"));
        assert!(!filters.matches("GET", "http", 80, &headers, "http://example.com"));
    }

    #[test]
    fn test_content_type_filter_requires_header_match() {
        let filters = RuleFilters {
            content_types: vec!["json".to_string()],
            ..Default::default()
        };

        let mut headers = HashMap::new();
        assert!(!filters.matches("GET", "https", 443, &headers, "https://example.com"));

        headers.insert("content-type".to_string(), "application/json".to_string());
        assert!(filters.matches("GET", "https", 443, &headers, "https://example.com"));

        headers.insert("content-type".to_string(), "text/html".to_string());
        assert!(!filters.matches("GET", "https", 443, &headers, "https://example.com"));
    }

    #[test]
    fn test_exclude_filter() {
        let filters = RuleFilters {
            exclude: vec!["/health".to_string(), "/metrics".to_string()],
            ..Default::default()
        };

        let headers = HashMap::new();
        assert!(filters.matches("GET", "https", 443, &headers, "https://example.com/api"));
        assert!(!filters.matches("GET", "https", 443, &headers, "https://example.com/health"));
        assert!(!filters.matches("GET", "https", 443, &headers, "https://example.com/metrics"));
    }

    #[test]
    fn test_whistle_wildcard_multi_star() {
        // ** in domain = any chars (no slash)
        assert!(whistle_wildcard_match(
            "https://**.example.com/",
            "https://sub.example.com/"
        ));
        assert!(whistle_wildcard_match(
            "https://**.example.com/",
            "https://deep.sub.example.com/"
        ));

        // ** in path = any path
        assert!(whistle_wildcard_match(
            "https://example.com/**",
            "https://example.com/a/b/c"
        ));

        // *** in path = anything
        assert!(whistle_wildcard_match(
            "https://example.com/api/***",
            "https://example.com/api/a/b?q=1"
        ));
    }
}
