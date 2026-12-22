//! Whistle-compatible rule parser
//!
//! Parses rules in whistle syntax format, supporting both normal and reverse syntax:
//! - Normal: `pattern operatorURI [operatorURI2] [filter1] [filter2]`
//! - Reverse: `operatorURI pattern [pattern2]`
//!
//! Examples:
//! - example.com host://127.0.0.1:8080
//! - /api/* resHeaders://{content-type: application/json}
//! - ^https://.*\.example\.com$ resCors://* reqDelay://1000
//! - host://127.0.0.1:8080 example.com (reverse syntax)

use super::types::{
    is_delimited_regex, parse_regex_with_flags, property_filter, BodyContent, CookieOptions, HeaderModifications,
    Pattern, ProxyAuth, Rule, RuleAction, RuleFilters, UrlParamModifications,
};
use crate::error::{PostGateError, Result};
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use uuid::Uuid;

// =============================================================================
// Public API
// =============================================================================

/// Parse whistle-compatible rules from text
pub fn parse_rules(content: &str) -> Result<Vec<Rule>> {
    parse_rules_with_inline(content).map(|(rules, _)| rules)
}

/// A line that could not be parsed completely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleIssue {
    /// 1-based line in the content that was parsed.
    pub line: usize,
    pub message: String,
    pub content: String,
}

/// Everything found in a rule text, including the lines that had to be skipped.
#[derive(Debug, Clone, Default)]
pub struct ParsedRules {
    pub rules: Vec<Rule>,
    pub inline_values: HashMap<String, String>,
    /// Lines that are not running because they are invalid.
    pub errors: Vec<RuleIssue>,
    /// Lines that run, but not entirely as written.
    pub warnings: Vec<RuleIssue>,
}

/// Parse rules AND inline value definitions from a rule-group's raw content.
///
/// Inline values are fenced blocks of the form:
/// ````text
/// ``` name
/// body line 1
/// body line 2
/// ```
/// ````
/// The opening fence is three backticks followed by a name; the body runs
/// until a matching closing fence of three backticks on its own line. These
/// definitions have higher precedence than the global Values store
/// (whistle v1.12.12+ behaviour).
///
/// Invalid lines are skipped; use [`parse_rules_report`] to find out which.
pub fn parse_rules_with_inline(content: &str) -> Result<(Vec<Rule>, HashMap<String, String>)> {
    let parsed = parse_rules_report(content);
    for issue in &parsed.errors {
        tracing::warn!(
            "Skipping invalid rule at line {}: {} - {}",
            issue.line,
            issue.content,
            issue.message
        );
    }
    Ok((parsed.rules, parsed.inline_values))
}

/// Parse rules and report every line that is invalid or only partly supported.
pub fn parse_rules_report(content: &str) -> ParsedRules {
    let (rule_lines, inline_values) = extract_inline_values(content);
    let mut parsed = ParsedRules {
        inline_values,
        ..Default::default()
    };

    for (index, line) in rule_lines.lines().enumerate() {
        let line = line.trim();

        // Whistle: only `#` starts a comment. `//` is NOT a comment (no-schema
        // pattern). File includes are expanded by `rules::external`.
        if line.is_empty() || line.starts_with('#') || super::external::is_external_include(line) {
            continue;
        }

        let issue = |message: String| RuleIssue {
            line: index + 1,
            message,
            content: line.to_string(),
        };
        let mut unknown = Vec::new();
        match parse_rule_line(line, &mut unknown) {
            Ok(rules) => {
                for action in rules.iter().flat_map(|rule| &rule.actions) {
                    if let RuleAction::Unsupported { protocol, value } = action {
                        let warning =
                            issue(format!("Unsupported Whistle protocol: {protocol}://{value}"));
                        if !parsed.warnings.contains(&warning) {
                            parsed.warnings.push(warning);
                        }
                    }
                }
                parsed.warnings.extend(
                    unknown
                        .iter()
                        .map(|token| issue(format!("Ignored, not a rule action or filter: {token}"))),
                );
                parsed.rules.extend(rules);
            }
            Err(PostGateError::RuleParse(message)) => parsed.errors.push(issue(message)),
            Err(e) => parsed.errors.push(issue(e.to_string())),
        }
    }

    parsed
}

/// Strip fenced ``` name\n…\n``` blocks from `content`, returning the cleaned
/// rule text and a name→body map.
fn extract_inline_values(content: &str) -> (String, HashMap<String, String>) {
    let mut cleaned = String::with_capacity(content.len());
    let mut values: HashMap<String, String> = HashMap::new();

    let mut in_block = false;
    let mut current_name = String::new();
    let mut current_body = String::new();
    let mut first_body_line = true;

    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_block {
                // Closing fence: the payload becomes the value.
                values.insert(current_name.clone(), current_body.clone());
                current_name.clear();
                current_body.clear();
                first_body_line = true;
                in_block = false;
                // Drop the closing fence from rule content.
                cleaned.push('\n');
                continue;
            } else {
                // Opening fence: anything after the backticks is the name.
                // Accept whistle plugin-namespace form ```whistle.plugin/name
                let name = trimmed.trim_start_matches('`').trim();
                if !name.is_empty() {
                    current_name = name.to_string();
                    current_body.clear();
                    in_block = true;
                    cleaned.push('\n');
                    continue;
                }
                // Fence with no name → treat as literal rule content.
            }
        }

        if in_block {
            if !first_body_line {
                current_body.push('\n');
            }
            first_body_line = false;
            current_body.push_str(line);
            // Blank lines stand in for the block so that reported line
            // numbers match the editor.
            cleaned.push('\n');
        } else {
            cleaned.push_str(line);
            cleaned.push('\n');
        }
    }

    // If the file ends mid-block, still capture what we have.
    if in_block && !current_name.is_empty() {
        values.insert(current_name, current_body);
    }

    (cleaned, values)
}

// =============================================================================
// Line Parsing — Normal & Reverse Syntax
// =============================================================================

/// Parse a single rule line, returning one or more rules.
/// Supports both normal syntax (pattern op1 op2 filter) and reverse syntax (op1 pattern1 pattern2).
/// Tokens that are neither an action nor a filter are collected in `unknown`.
fn parse_rule_line(line: &str, unknown: &mut Vec<String>) -> Result<Vec<Rule>> {
    let tokens = split_action_string(line);

    if tokens.len() < 2 {
        return Err(PostGateError::RuleParse(format!(
            "Invalid rule format (need at least 2 tokens): {}",
            line
        )));
    }

    // Apply shorthand expansions to each token
    let tokens: Vec<String> = tokens.into_iter().map(|t| format_shorthand(&t)).collect();

    // Find the pattern index using whistle's algorithm
    let pattern_index = index_of_pattern(&tokens);

    if pattern_index == 0 {
        // Normal syntax: pattern op1 op2 filter1 filter2
        parse_normal_syntax(&tokens, line, unknown)
    } else if pattern_index > 0 {
        // Reverse syntax: op1 [op2] pattern1 [pattern2]
        parse_reverse_syntax(&tokens, pattern_index, line)
    } else {
        // Couldn't determine pattern — treat first token as pattern (fallback)
        parse_normal_syntax(&tokens, line, unknown)
    }
}

/// Normal syntax: first token is pattern, rest are operators + filters
fn parse_normal_syntax(
    tokens: &[String],
    raw_line: &str,
    unknown: &mut Vec<String>,
) -> Result<Vec<Rule>> {
    let pattern_str = &tokens[0];
    let rest = &tokens[1..];

    let (negated, pattern) = parse_pattern(pattern_str)?;
    let (actions, filters) = parse_actions_and_filters_from_tokens(rest, unknown)?;

    if actions.is_empty() {
        return Err(PostGateError::RuleParse(format!(
            "No valid actions found in: {}",
            raw_line
        )));
    }

    Ok(vec![Rule {
        id: Uuid::new_v4().to_string(),
        pattern,
        filters: if filters.is_empty() {
            None
        } else {
            Some(filters)
        },
        actions,
        enabled: true,
        priority: 0,
        raw_line: raw_line.to_string(),
        negated,
    }])
}

/// Reverse syntax: tokens before pattern_index are operators, tokens at/after are patterns.
/// Generate cross-product: each operator × each pattern.
fn parse_reverse_syntax(
    tokens: &[String],
    pattern_index: usize,
    raw_line: &str,
) -> Result<Vec<Rule>> {
    let mut operators = Vec::new();
    let mut patterns = Vec::new();
    let mut filters = RuleFilters::default();

    // Tokens before pattern_index: could be operators or filters
    for token in &tokens[..pattern_index] {
        if parse_filter_token(token, &mut filters)? {
            continue;
        }
        operators.push(token.as_str());
    }

    // Tokens at/after pattern_index: patterns, but some might still be operators or filters
    for token in &tokens[pattern_index..] {
        if parse_filter_token(token, &mut filters)? {
            continue;
        }
        if is_pattern_token(token) || is_host_value(token).is_none() && !has_protocol(token) {
            patterns.push(token.as_str());
        } else {
            operators.push(token);
        }
    }

    if operators.is_empty() || patterns.is_empty() {
        return Err(PostGateError::RuleParse(format!(
            "Reverse syntax needs at least 1 operator and 1 pattern: {}",
            raw_line
        )));
    }

    // Generate cross-product
    let mut rules = Vec::new();
    for op_str in &operators {
        let actions = parse_action_token(op_str)?;
        if !actions.is_empty() {
            for pat_str in &patterns {
                let (negated, pattern) = parse_pattern(pat_str)?;
                rules.push(Rule {
                    id: Uuid::new_v4().to_string(),
                    pattern,
                    filters: if filters.is_empty() {
                        None
                    } else {
                        Some(filters.clone())
                    },
                    actions: actions.clone(),
                    enabled: true,
                    priority: 0,
                    raw_line: raw_line.to_string(),
                    negated,
                });
            }
        }
    }

    if rules.is_empty() {
        return Err(PostGateError::RuleParse(format!(
            "No valid rules generated from reverse syntax: {}",
            raw_line
        )));
    }

    Ok(rules)
}

// =============================================================================
// Pattern Detection (whistle's indexOfPattern / isPattern)
// =============================================================================

/// Find the index of the first pattern token in the list.
/// Returns 0 if first token is a pattern (normal syntax), >0 for reverse syntax.
fn index_of_pattern(tokens: &[String]) -> usize {
    let mut ip_index: Option<usize> = None;

    for (i, token) in tokens.iter().enumerate() {
        if is_pattern_token(token) {
            return i;
        }
        if !has_protocol(token) && !is_filter_token(token) {
            if is_host_value(token).is_none() {
                // Not a protocol action, not a bare IP — must be a pattern
                return i;
            } else if ip_index.is_none() {
                ip_index = Some(i);
            }
        }
    }

    // Fallback: first IP-like token is the pattern
    ip_index.unwrap_or(0)
}

/// Whether a token is a filter such as `m:GET` or `excludeFilter:///x/`.
fn is_filter_token(token: &str) -> bool {
    !matches!(parse_filter_token(token, &mut RuleFilters::default()), Ok(false))
}

/// Check if a token looks like a pattern (not an operator).
/// Whistle's isPattern() logic.
fn is_pattern_token(token: &str) -> bool {
    // Port pattern: :8080 or !:8080
    if is_port_pattern(token) {
        return true;
    }
    // Exact pattern: starts with $
    if token.starts_with('$') {
        return true;
    }
    // Regex URL: starts with ^
    if token.starts_with('^') {
        return true;
    }
    // No-schema pattern: starts with // (but not ///)
    if token.starts_with("//") && !token.starts_with("///") {
        return true;
    }
    // Negative pattern: starts with !
    if token.starts_with('!') {
        return true;
    }
    // Web protocol URL (http://, https://, ws://, wss://, tunnel://)
    if token.starts_with("http://")
        || token.starts_with("https://")
        || token.starts_with("ws://")
        || token.starts_with("wss://")
        || token.starts_with("tunnel://")
    {
        return true;
    }
    // Regex: /pattern/ format
    if is_regex_pattern(token) {
        return true;
    }
    // Dot-suffix pattern: .json, .html$, etc.
    if is_dot_suffix_pattern(token) {
        return true;
    }
    // Wildcard in domain-like token (contains * but has dots)
    if token.contains('*') && token.contains('.') && !token.contains("://") {
        return true;
    }
    false
}

/// Check if token is a regex pattern: /something/[flags]
fn is_regex_pattern(s: &str) -> bool {
    is_delimited_regex(s)
}

/// Check if token is a port pattern: :1234 or !:1234
fn is_port_pattern(s: &str) -> bool {
    let s = s.strip_prefix('!').unwrap_or(s);
    if let Some(rest) = s.strip_prefix(':') {
        rest.len() <= 5 && !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
    } else {
        false
    }
}

/// Check if token is a dot-suffix pattern: .json, .html$, etc.
fn is_dot_suffix_pattern(s: &str) -> bool {
    let s = s.strip_prefix('!').unwrap_or(s);
    if !s.starts_with('.') || s.len() < 2 {
        return false;
    }
    let rest = s.strip_suffix('$').unwrap_or(s);
    rest[1..].chars().all(|c| c.is_alphanumeric() || c == '-')
}

/// Check if a token has a known protocol (action format like host://...)
fn has_protocol(token: &str) -> bool {
    if let Some(idx) = token.find("://") {
        let proto = &token[..idx].to_lowercase();
        // Check if it's a known action protocol (not a web URL protocol)
        matches!(
            proto.as_str(),
            "host"
                | "hosts"
                | "xhost"
                | "file"
                | "redirect"
                | "statuscode"
                | "status"
                | "replacestatus"
                | "style"
                | "rule"
                | "pipe"
                | "pac"
                | "https2http-proxy"
                | "http2https-proxy"
                | "internal-proxy"
                | "reqheaders"
                | "reqheader"
                | "reqbody"
                | "reqtype"
                | "reqcharset"
                | "urlparams"
                | "params"
                | "reqmerge"
                | "pathreplace"
                | "urlreplace"
                | "method"
                | "cache"
                | "responsefor"
                | "rulesfile"
                | "rulefile"
                | "rulescript"
                | "rulescripts"
                | "reqscript"
                | "reqrules"
                | "resscript"
                | "resrules"
                | "framescript"
                | "ua"
                | "useragent"
                | "referer"
                | "referrer"
                | "auth"
                | "reqcookies"
                | "reqcookie"
                | "forwardedfor"
                | "xff"
                | "reqreplace"
                | "resheaders"
                | "resheader"
                | "headerreplace"
                | "resmerge"
                | "resbody"
                | "htmlbody"
                | "cssbody"
                | "jsbody"
                | "resreplace"
                | "rescookies"
                | "rescookie"
                | "restype"
                | "contenttype"
                | "rescharset"
                | "charset"
                | "trailers"
                | "attachment"
                | "download"
                | "htmlappend"
                | "htmlprepend"
                | "jsappend"
                | "jsprepend"
                | "cssappend"
                | "cssprepend"
                | "html"
                | "js"
                | "css"
                | "reqcors"
                | "rescors"
                | "cors"
                | "reqdelay"
                | "delay"
                | "resdelay"
                | "reqspeed"
                | "resspeed"
                | "speed"
                | "debug"
                | "weinre"
                | "plugin"
                | "log"
                | "ignore"
                | "filter"
                | "skip"
                | "enable"
                | "disable"
                | "proxy"
                | "http-proxy"
                | "httpproxy"
                | "https-proxy"
                | "httpsproxy"
                | "xproxy"
                | "xhttp-proxy"
                | "xhttps-proxy"
                | "xsocks"
                | "rawfile"
                | "xfile"
                | "xrawfile"
                | "tpl"
                | "xtpl"
                | "socks"
                | "socks5"
                | "socks4"
                | "jsonbody"
                | "json"
                | "timeout"
                | "delete"
                | "echo"
                | "mock"
                | "htmlreplace"
                | "jsreplace"
                | "cssreplace"
                | "reqprepend"
                | "reqappend"
                | "resprepend"
                | "resappend"
                | "reqwrite"
                | "reswrite"
                | "reqwriteraw"
                | "reswriteraw"
                | "cipher"
                | "tlsoptions"
                | "snicallback"
                | "301"
                | "302"
                | "307"
                | "308"
                | "includefilter"
                | "excludefilter"
        )
    } else {
        false
    }
}

/// Check if token is a bare IP address (with optional port).
/// Returns Some((host, port)) if it's an IP, None otherwise.
fn is_host_value(token: &str) -> Option<(String, Option<u16>)> {
    // IPv6 bracket format: [::1]:8080 or [::1]
    if token.starts_with('[') {
        if let Some(bracket_end) = token.find(']') {
            let ip = &token[1..bracket_end];
            let rest = &token[bracket_end + 1..];
            if rest.is_empty() {
                return Some((ip.to_string(), None));
            }
            if let Some(port_str) = rest.strip_prefix(':') {
                if let Ok(port) = port_str.parse::<u16>() {
                    return Some((ip.to_string(), Some(port)));
                }
            }
        }
        return None;
    }

    // IPv4 with optional port: 127.0.0.1:8080
    let (ip, port) = match token.rsplit_once(':') {
        Some((ip, port)) => (ip, Some(port.parse::<u16>().ok()?)),
        None => (token, None),
    };
    ip.parse::<std::net::Ipv4Addr>().ok()?;
    Some((ip.to_string(), port))
}

/// Split `host/path?query` (no scheme) when the part before the first `/` is a
/// plausible host, with or without a port.
fn split_host_and_path(s: &str) -> Option<(&str, &str)> {
    let (host, path) = s.split_at(s.find('/')?);
    (!host.is_empty()
        && host
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']')))
    .then_some((host, path))
}

/// Strip the fragment, which is never part of a request.
fn pattern_path(path: &str) -> Option<String> {
    let path = path.split('#').next().unwrap_or(path);
    (!path.is_empty()).then(|| path.to_string())
}

// =============================================================================
// Pattern Parsing
// =============================================================================

/// Parse a pattern string into a Pattern, returning (negated, Pattern).
fn parse_pattern(s: &str) -> Result<(bool, Pattern)> {
    let (negated, s) = if let Some(stripped) = s.strip_prefix('!') {
        (true, stripped)
    } else {
        (false, s)
    };

    // Exact match: $pattern
    if let Some(rest) = s.strip_prefix('$') {
        if rest.is_empty() {
            return Err(PostGateError::RuleParse("Empty exact pattern".into()));
        }
        let exact = if rest.contains("://") {
            url::Url::parse(rest).map(|url| url.to_string())
        } else {
            // `$a.com/x` is exact for every scheme
            let host_path = rest.strip_prefix("//").unwrap_or(rest);
            url::Url::parse(&format!("http://{host_path}"))
                .map(|url| url.as_str()["http://".len()..].to_string())
        }
        .unwrap_or_else(|_| rest.to_string());
        return Ok((negated, Pattern::Exact(exact)));
    }

    // Port pattern: :8080
    if let Some(rest) = s.strip_prefix(':') {
        if let Ok(port) = rest.parse::<u16>() {
            return Ok((negated, Pattern::Port(port)));
        }
    }

    // No-schema pattern: //host/path (but not ///)
    if s.starts_with("//") && !s.starts_with("///") {
        let rest = &s[2..];
        let host_end = rest.find(&['/', '?', '#'][..]).unwrap_or(rest.len());
        let host = rest[..host_end].to_ascii_lowercase();

        if host.contains('*') || rest[host_end..].contains('*') {
            return Ok((negated, Pattern::Wildcard(s.to_string())));
        }
        let path = pattern_path(&rest[host_end..]);
        return Ok((negated, Pattern::NoSchema { host, path }));
    }

    // Dot-suffix pattern: .json, .html$
    if is_dot_suffix_pattern(s) {
        let anchored = s.ends_with('$');
        let suffix = if anchored { &s[..s.len() - 1] } else { s };
        let regex_str = if anchored {
            format!("{}$", regex::escape(suffix))
        } else {
            format!("{}([?#/]|$)", regex::escape(suffix))
        };
        let regex = Regex::new(&regex_str)
            .map_err(|e| PostGateError::RuleParse(format!("Invalid dot-suffix regex: {}", e)))?;
        return Ok((negated, Pattern::Regex(regex)));
    }

    // Regex URL pattern: ^ prefix with wildcard expansion
    // Whistle: ^ = case-insensitive, ^^ = case-sensitive
    if s.starts_with('^') {
        let caret_count = s.chars().take_while(|&c| c == '^').count();
        let rest = &s[caret_count..];
        let case_insensitive = caret_count == 1;
        let has_raw_regex_syntax = rest.contains('\\')
            || rest.contains('(')
            || rest.contains('|')
            || (rest.contains('[') && !rest.starts_with('['));

        // Check if this is a raw regex (e.g. ^https://.*\.example\.com$)
        // vs a whistle regex URL (domain-like with * wildcards)
        if !has_raw_regex_syntax && (rest.contains("://") || rest.contains('.') || rest.contains('*'))
        {
            let end_anchored = rest.ends_with('$');
            let clean_rest = if end_anchored {
                &rest[..rest.len() - 1]
            } else {
                rest
            };
            // Whistle regex URL pattern — compile with wildcard expansion
            let regex_str = compile_regex_url_pattern(clean_rest, case_insensitive, end_anchored);
            let regex = Regex::new(&regex_str)
                .map_err(|e| PostGateError::RuleParse(format!("Invalid regex URL: {}", e)))?;
            return Ok((negated, Pattern::Regex(regex)));
        } else {
            // Raw regex: ^pattern
            let prefix = if case_insensitive { "(?i)^" } else { "^" };
            let full = format!("{}{}", prefix, rest);
            let regex = Regex::new(&full)
                .map_err(|e| PostGateError::RuleParse(format!("Invalid regex: {}", e)))?;
            return Ok((negated, Pattern::Regex(regex)));
        }
    }

    // Regex pattern (enclosed in /regex/flags)
    if is_regex_pattern(s) {
        if let Some(regex_str) = parse_regex_with_flags(s) {
            let regex = Regex::new(&regex_str)
                .map_err(|e| PostGateError::RuleParse(format!("Invalid regex: {}", e)))?;
            return Ok((negated, Pattern::Regex(regex)));
        }
    }

    // URL pattern with protocol
    if s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("ws://")
        || s.starts_with("wss://")
    {
        return Ok((negated, parse_url_pattern(s)?));
    }

    // Wildcard pattern. A `?` after the path starts a query instead.
    if s.contains('*') || s.split('/').next().is_some_and(|host| host.contains('?')) {
        return Ok((negated, Pattern::Wildcard(s.to_string())));
    }

    // Path prefix (starts with /)
    if s.starts_with('/') {
        if s.contains('?') {
            // `/api?type=1`: any host, with the query as a prefix
            return Ok((negated, Pattern::Wildcard(s.to_string())));
        }
        return Ok((negated, Pattern::PathPrefix(s.to_string())));
    }

    // Bare host with an explicit port (example.com:8443) is a no-schema URL
    // pattern, not a domain literal containing a colon.
    let has_explicit_domain_port = s
        .rsplit_once(':')
        .is_some_and(|(host, port)| host.contains('.') && port.parse::<u16>().is_ok());
    if matches!(is_host_value(s), Some((_, Some(_)))) || has_explicit_domain_port {
        return Ok((
            negated,
            Pattern::NoSchema {
                host: s.to_ascii_lowercase(),
                path: None,
            },
        ));
    }

    // Domain pattern (contains dots but no /)
    if s.contains('.') && !s.contains('/') {
        return Ok((negated, Pattern::Domain(s.to_ascii_lowercase())));
    }

    // Host+path pattern without protocol (e.g., vm.gtimg.cn/path/to/file.js or
    // localhost:3000/api). Whistle treats these as no-schema patterns.
    if let Some((host, path)) = split_host_and_path(s) {
        return Ok((
            negated,
            Pattern::NoSchema {
                host: host.to_ascii_lowercase(),
                path: pattern_path(path),
            },
        ));
    }

    // Default to exact match
    Ok((negated, Pattern::Exact(s.to_string())))
}

/// Compile a whistle ^ prefix regex URL pattern.
/// Handles domain/path/query wildcard expansion.
fn compile_regex_url_pattern(pattern: &str, case_insensitive: bool, end_anchored: bool) -> String {
    let mut result = String::new();

    if case_insensitive {
        result.push_str("(?i)");
    }
    result.push('^');

    // Split into protocol, domain, path, query
    let (proto, rest) = if let Some(idx) = pattern.find("://") {
        (&pattern[..idx + 3], &pattern[idx + 3..])
    } else {
        ("", pattern)
    };

    let (domain_path, query) = if let Some(idx) = rest.find('?') {
        (&rest[..idx], Some(&rest[idx..]))
    } else {
        (rest, None)
    };

    let (domain, path) = if let Some(idx) = domain_path.find('/') {
        (&domain_path[..idx], Some(&domain_path[idx..]))
    } else {
        (domain_path, None)
    };

    // Protocol
    if proto.is_empty() {
        result.push_str("[a-z]+://");
    } else {
        result.push_str(&regex::escape(proto));
    }

    // Domain — expand wildcards
    result.push_str(&expand_wildcards_domain(domain));

    // Optional port
    if !domain.contains(':') {
        result.push_str("(?::\\d+)?");
    }

    // Path
    if let Some(p) = path {
        result.push_str(&expand_wildcards_path(p));
    }

    // Query
    if let Some(q) = query {
        result.push_str(&expand_wildcards_query(q));
    }

    if end_anchored {
        result.push('$');
    }

    result
}

/// Expand wildcards in domain part for regex URL patterns
fn expand_wildcards_domain(domain: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = domain.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '*' {
            let count = chars[i..].iter().take_while(|&&c| c == '*').count();
            i += count;
            if count >= 3 && i < chars.len() && chars[i] == '.' {
                result.push_str("(?:[^/?]*\\.)?");
                i += 1;
            } else if count >= 2 {
                result.push_str("[^/?]*");
            } else {
                result.push_str("[^/?.]*");
            }
        } else {
            result.push_str(&regex::escape(&chars[i].to_string()));
            i += 1;
        }
    }

    result
}

/// Expand wildcards in path part for regex URL patterns
fn expand_wildcards_path(path: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = path.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '*' {
            let count = chars[i..].iter().take_while(|&&c| c == '*').count();
            i += count;
            if count >= 3 {
                result.push_str(".*");
            } else if count >= 2 {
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

/// Expand wildcards in query part for regex URL patterns
fn expand_wildcards_query(query: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = query.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '*' {
            let count = chars[i..].iter().take_while(|&&c| c == '*').count();
            i += count;
            if count >= 2 {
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

/// Parse a URL pattern into Pattern::Url
fn parse_url_pattern(s: &str) -> Result<Pattern> {
    let (protocol, rest) = if let Some(idx) = s.find("://") {
        (Some(s[..idx].to_string()), &s[idx + 3..])
    } else {
        (None, s)
    };

    // Find host boundary: could be /, ?, or #
    let host_end = rest.find(&['/', '?', '#'][..]).unwrap_or(rest.len());
    let host = rest[..host_end].to_ascii_lowercase();

    if rest.contains('*') {
        return Ok(Pattern::Wildcard(s.to_string()));
    }
    let path = pattern_path(&rest[host_end..]);

    Ok(Pattern::Url {
        protocol,
        host,
        path,
    })
}

// =============================================================================
// Shorthand Expansion
// =============================================================================

/// Apply whistle shorthand expansions to a token
fn format_shorthand(token: &str) -> String {
    // File path shorthand: /absolute/path → file:///absolute/path
    // (but NOT /regex/ patterns or /path patterns that start the rule)
    // We handle this carefully: only in action context, not pattern context
    // The caller context determines if this is useful.

    // <path> → file://<path>
    if token.starts_with('<') && token.ends_with('>') {
        return format!("file://{}", token);
    }

    // (value) → file://(value)
    if token.starts_with('(') && token.ends_with(')') {
        return format!("file://{}", token);
    }

    // No changes for most tokens
    token.to_string()
}

// =============================================================================
// Actions & Filters Parsing
// =============================================================================

/// Parse actions and filters from a slice of tokens
fn parse_actions_and_filters_from_tokens(
    tokens: &[String],
    unknown: &mut Vec<String>,
) -> Result<(Vec<RuleAction>, RuleFilters)> {
    let mut actions = Vec::new();
    let mut filters = RuleFilters::default();

    for token in tokens {
        if parse_filter_token(token, &mut filters)? {
            continue;
        }
        let parsed = parse_action_token(token)?;
        if parsed.is_empty() {
            unknown.push(token.clone());
        }
        actions.extend(parsed);
    }

    Ok((actions, filters))
}

/// Parse one operator token. Most yield a single action; the replace operators
/// accept several `old=new` pairs at once.
fn parse_action_token(token: &str) -> Result<Vec<RuleAction>> {
    let make: fn((String, String)) -> RuleAction = match token
        .split_once("://")
        .map(|(protocol, _)| protocol.to_ascii_lowercase())
        .as_deref()
    {
        Some("pathreplace" | "urlreplace") => |(pattern, replacement)| RuleAction::PathReplace {
            pattern,
            replacement,
        },
        Some("reqreplace") => |(pattern, replacement)| RuleAction::RequestReplace {
            regex: is_regex_replacement(&pattern),
            pattern,
            replacement,
        },
        Some("resreplace") => |(pattern, replacement)| RuleAction::ResponseReplace {
            regex: is_regex_replacement(&pattern),
            pattern,
            replacement,
        },
        Some("htmlreplace") => |(pattern, replacement)| RuleAction::HtmlReplace {
            regex: is_regex_replacement(&pattern),
            pattern,
            replacement,
        },
        Some("jsreplace") => |(pattern, replacement)| RuleAction::JsReplace {
            regex: is_regex_replacement(&pattern),
            pattern,
            replacement,
        },
        Some("cssreplace") => |(pattern, replacement)| RuleAction::CssReplace {
            regex: is_regex_replacement(&pattern),
            pattern,
            replacement,
        },
        _ => return Ok(parse_single_action(token)?.into_iter().collect()),
    };
    let value = &token[token.find("://").map_or(0, |idx| idx + 3)..];
    let template = template_text(value);
    let mut actions: Vec<_> = parse_replace_pairs(template.unwrap_or(value))?
        .into_iter()
        .map(make)
        .collect();
    if template.is_some() {
        for action in &mut actions {
            mark_template_values(action);
        }
    }
    Ok(actions)
}

/// Whether a replace pattern is a regex literal rather than plain text.
pub(crate) fn is_regex_replacement(pattern: &str) -> bool {
    is_delimited_regex(pattern) || pattern.starts_with('^')
}

/// Try to parse a token as a filter. Returns true if it was a filter.
fn parse_filter_token(s: &str, filters: &mut RuleFilters) -> Result<bool> {
    // Check includeFilter/excludeFilter BEFORE the :// guard,
    // because these use :// as part of their prefix
    if let Some(value) = s
        .strip_prefix("excludeFilter://")
        .or_else(|| s.strip_prefix("excludeFilter:"))
    {
        validate_property_filter(value)?;
        filters.exclude.push(value.to_string());
        return Ok(true);
    }

    if let Some(value) = s
        .strip_prefix("includeFilter://")
        .or_else(|| s.strip_prefix("includeFilter:"))
    {
        validate_property_filter(value)?;
        filters.include.push(value.to_string());
        return Ok(true);
    }

    // filter:// protocol format (whistle unified filter syntax)
    // filter:///regex/i → pattern filter (include)
    // filter://m:GET → method filter
    // filter://s:404 → status filter
    // filter://h:content-type=json → header filter
    if let Some(value) = s.strip_prefix("filter://") {
        return parse_filter_value(value, filters, false);
    }

    // IMPORTANT: Skip if this looks like an action (protocol://value format)
    if s.contains("://") {
        return Ok(false);
    }

    // Method filter: m:GET,POST or method:GET
    if let Some(value) = s.strip_prefix("m:").or_else(|| s.strip_prefix("method:")) {
        filters
            .methods
            .extend(value.split(',').map(|s| s.trim().to_uppercase()));
        return Ok(true);
    }

    // Protocol filter: p:https,wss or protocol:https
    if let Some(value) = s.strip_prefix("p:").or_else(|| s.strip_prefix("protocol:")) {
        filters
            .protocols
            .extend(value.split(',').map(|s| s.trim().to_lowercase()));
        return Ok(true);
    }

    // Port filter: port:443,8080
    if let Some(value) = s.strip_prefix("port:") {
        filters
            .ports
            .extend(parse_number_list(value)?);
        return Ok(true);
    }

    // Request-only content type filter
    if let Some(value) = s.strip_prefix("reqContentType:") {
        filters
            .req_content_types
            .extend(value.split(',').map(|s| s.trim().to_string()));
        return Ok(true);
    }

    // Response-only content type filter
    if let Some(value) = s.strip_prefix("resContentType:") {
        filters
            .res_content_types
            .extend(value.split(',').map(|s| s.trim().to_string()));
        return Ok(true);
    }

    // Generic content type filter
    if let Some(value) = s
        .strip_prefix("ct:")
        .or_else(|| s.strip_prefix("contentType:"))
    {
        filters
            .content_types
            .extend(value.split(',').map(|s| s.trim().to_string()));
        return Ok(true);
    }

    // IP filter
    if let Some(value) = s
        .strip_prefix("i:")
        .or_else(|| s.strip_prefix("ip:"))
        .or_else(|| s.strip_prefix("clientIp:"))
    {
        filters
            .client_ips
            .extend(value.split(',').map(|s| s.trim().to_string()));
        return Ok(true);
    }

    // Host filter
    if let Some(value) = s
        .strip_prefix("h:")
        .or_else(|| s.strip_prefix("host:"))
        .or_else(|| s.strip_prefix("hostname:"))
    {
        filters
            .hosts
            .extend(value.split(',').map(|s| s.trim().to_string()));
        return Ok(true);
    }

    // Status code filter
    if let Some(value) = s
        .strip_prefix("s:")
        .or_else(|| s.strip_prefix("statusCode:"))
    {
        filters
            .status_codes
            .extend(parse_number_list(value)?);
        return Ok(true);
    }

    Ok(false)
}

/// Parse the numbers of a `s:404,500` / `port:80,443` filter. A typo must not
/// silently turn the filter off and apply the rule to everything.
fn parse_number_list(value: &str) -> Result<Vec<u16>> {
    value
        .split(',')
        .map(|n| {
            n.trim()
                .parse()
                .map_err(|_| PostGateError::RuleParse(format!("Invalid number in filter: {n}")))
        })
        .collect()
}

fn validate_property_filter(value: &str) -> Result<()> {
    match property_filter(value) {
        Some(("port", ports)) => parse_number_list(ports).map(|_| ()),
        Some(("s", codes)) => parse_number_list(&codes.replace(['x', '*'], "0")).map(|_| ()),
        None if value.starts_with("b:") || value.starts_with("body:") => Err(
            PostGateError::RuleParse(format!("Body filters are not supported: {value}")),
        ),
        _ => Ok(()),
    }
}

/// Parse filter:// value content into the appropriate filter field.
/// Handles: m:, s:, h:, /regex/, etc.
fn parse_filter_value(value: &str, filters: &mut RuleFilters, _is_exclude: bool) -> Result<bool> {
    // filter://!m:GET → everything except GET
    if let Some(excluded) = value.strip_prefix('!') {
        validate_property_filter(excluded)?;
        filters.exclude.push(excluded.to_string());
        return Ok(true);
    }

    // Method sub-filter: filter://m:GET
    if let Some(v) = value
        .strip_prefix("m:")
        .or_else(|| value.strip_prefix("method:"))
    {
        filters
            .methods
            .extend(v.split(',').map(|s| s.trim().to_uppercase()));
        return Ok(true);
    }

    // Status code sub-filter: filter://s:404
    if let Some(v) = value
        .strip_prefix("s:")
        .or_else(|| value.strip_prefix("statusCode:"))
    {
        filters
            .status_codes
            .extend(parse_number_list(v)?);
        return Ok(true);
    }

    // Header sub-filter: filter://h:content-type=json
    if let Some(v) = value
        .strip_prefix("h:")
        .or_else(|| value.strip_prefix("header:"))
    {
        if let Some(eq_idx) = v.find('=') {
            let key = v[..eq_idx].to_string();
            let val = v[eq_idx + 1..].to_string();
            filters.headers.insert(key, val);
        }
        return Ok(true);
    }

    // IP sub-filter: filter://i:127.0.0.1
    if let Some(v) = value
        .strip_prefix("i:")
        .or_else(|| value.strip_prefix("ip:"))
    {
        filters
            .client_ips
            .extend(v.split(',').map(|s| s.trim().to_string()));
        return Ok(true);
    }

    // Protocol sub-filter: filter://p:https
    if let Some(v) = value
        .strip_prefix("p:")
        .or_else(|| value.strip_prefix("protocol:"))
    {
        filters
            .protocols
            .extend(v.split(',').map(|s| s.trim().to_lowercase()));
        return Ok(true);
    }

    // Port sub-filter: filter://port:443
    if let Some(v) = value.strip_prefix("port:") {
        filters
            .ports
            .extend(parse_number_list(v)?);
        return Ok(true);
    }

    // Regex pattern filter: filter:///regex/i
    // Treated as include filter
    if value.starts_with('/') || value.starts_with('^') || value.contains(".*") {
        filters.include.push(value.to_string());
        return Ok(true);
    }

    // Default: treat as include pattern
    filters.include.push(value.to_string());
    Ok(true)
}

/// The text between the backticks of `` `a=${path}&b=${url}` ``. A reference to
/// a stored value (`` `{name}` ``) is not included; it is resolved as a whole.
fn template_text(value: &str) -> Option<&str> {
    let value = strip_whistle_inline_parens(value.trim()).trim();
    let text = value.strip_prefix('`')?.strip_suffix('`')?;
    (!text.contains('`') && whole_value_ref(value).is_none()).then_some(text)
}

/// Turn every value of a list-like action into a template of its own, because
/// values are expanded one by one. Returns false for actions holding a single
/// text, which keeps its backticks as written.
fn mark_template_values(action: &mut RuleAction) -> bool {
    fn mark(value: &mut String) {
        if value.contains("${") {
            *value = format!("`{value}`");
        }
    }
    match action {
        RuleAction::RequestHeaders { modifications }
        | RuleAction::ResponseHeaders { modifications } => {
            modifications.set.values_mut().for_each(mark);
            modifications.append.values_mut().for_each(mark);
        }
        RuleAction::UrlParams { modifications } => {
            modifications.set.values_mut().for_each(mark);
            modifications.append.values_mut().for_each(mark);
        }
        RuleAction::RequestCookies { cookies, .. } => cookies.values_mut().for_each(mark),
        RuleAction::ResponseCookies { cookies, .. } => {
            cookies.values_mut().for_each(|options| mark(&mut options.value));
        }
        RuleAction::Auth { username, password } => {
            mark(username);
            mark(password);
        }
        RuleAction::PathReplace { replacement, .. }
        | RuleAction::RequestReplace { replacement, .. }
        | RuleAction::ResponseReplace { replacement, .. }
        | RuleAction::HtmlReplace { replacement, .. }
        | RuleAction::JsReplace { replacement, .. }
        | RuleAction::CssReplace { replacement, .. } => mark(replacement),
        _ => return false,
    }
    true
}

/// Parse a single action token into a RuleAction
fn parse_single_action(s: &str) -> Result<Option<RuleAction>> {
    // IMPORTANT: Check for bare URLs FIRST before protocol://value parsing
    if s.starts_with("http://") || s.starts_with("https://") {
        return Ok(Some(RuleAction::Host {
            target: s.to_string(),
        }));
    }

    // Parse protocol://value format
    if let Some(idx) = s.find("://") {
        let protocol = &s[..idx].to_lowercase();
        let value = &s[idx + 3..];

        if let Some(template) = template_text(value) {
            let parsed = parse_single_action(&format!("{protocol}://{template}"));
            if let Ok(Some(mut action)) = parsed {
                if mark_template_values(&mut action) {
                    return Ok(Some(action));
                }
            }
        }

        let action = match protocol.as_str() {
            // === HOST/REDIRECT ACTIONS ===
            "host" | "hosts" | "xhost" => RuleAction::Host {
                target: value.to_string(),
            },

            "file" | "xfile" => RuleAction::File { path: value.into() },

            "redirect" | "302" => RuleAction::Redirect {
                url: value.to_string(),
                status: 302,
            },

            "301" => RuleAction::Redirect {
                url: value.to_string(),
                status: 301,
            },

            "307" => RuleAction::Redirect {
                url: value.to_string(),
                status: 307,
            },

            "308" => RuleAction::Redirect {
                url: value.to_string(),
                status: 308,
            },

            "statuscode" | "status" | "replacestatus" => {
                let value = strip_whistle_inline_parens(value.trim());
                let code: u16 = value.parse().map_err(|_| {
                    PostGateError::RuleParse(format!("Invalid status code: {}", value))
                })?;
                if !(100..=999).contains(&code) {
                    return Err(PostGateError::RuleParse(format!(
                        "HTTP status code out of range (expected 100..=999): {}",
                        code
                    )));
                }
                if protocol == "replacestatus" {
                    RuleAction::ReplaceStatus { code }
                } else {
                    RuleAction::StatusCode { code }
                }
            }

            // === REQUEST MODIFICATIONS ===
            "reqheaders" | "reqheader" => {
                let modifications = parse_header_modifications(value)?;
                RuleAction::RequestHeaders { modifications }
            }

            "reqbody" => RuleAction::RequestBody {
                content: parse_body_content(value)?,
            },

            "urlparams" => {
                let modifications = parse_url_param_modifications(value)?;
                RuleAction::UrlParams { modifications }
            }

            "params" | "reqmerge" => RuleAction::RequestMerge {
                content: parse_body_content(value)?,
            },

            "method" => RuleAction::Method {
                method: if value.contains('{') {
                    value.to_string()
                } else {
                    value.to_uppercase()
                },
            },

            "reqtype" => RuleAction::RequestType {
                content_type: value.to_string(),
            },

            "reqcharset" => RuleAction::RequestCharset {
                charset: value.to_string(),
            },

            "ua" | "useragent" => RuleAction::UserAgent {
                value: value.to_string(),
            },

            "referer" | "referrer" => RuleAction::Referer {
                value: value.to_string(),
            },

            "auth" => {
                let (username, password) = parse_auth(value)?;
                RuleAction::Auth { username, password }
            }

            "reqcookies" | "reqcookie" => {
                match whole_value_ref(value) {
                    Some(name) => RuleAction::RequestCookies {
                        cookies: HashMap::new(),
                        value_ref: Some(name),
                    },
                    None => RuleAction::RequestCookies {
                        cookies: parse_simple_cookies(value)?,
                        value_ref: None,
                    },
                }
            }

            "forwardedfor" | "xff" => RuleAction::ForwardedFor {
                value: value.to_string(),
            },

            // === RESPONSE MODIFICATIONS ===
            "resheaders" | "resheader" | "headerreplace" => {
                let modifications = parse_header_modifications(value)?;
                RuleAction::ResponseHeaders { modifications }
            }

            "resbody" => RuleAction::ResponseBody {
                content: parse_body_content(value)?,
            },

            "resmerge" => RuleAction::ResponseMerge {
                content: parse_body_content(value)?,
            },

            "htmlbody" => RuleAction::HtmlBody {
                content: value.to_string(),
            },

            "cssbody" => RuleAction::CssBody {
                content: value.to_string(),
            },

            "jsbody" => RuleAction::JsBody {
                content: value.to_string(),
            },

            "rescookies" | "rescookie" => {
                match whole_value_ref(value) {
                    Some(name) => RuleAction::ResponseCookies {
                        cookies: HashMap::new(),
                        value_ref: Some(name),
                    },
                    None => RuleAction::ResponseCookies {
                        cookies: parse_response_cookies(value)?,
                        value_ref: None,
                    },
                }
            }

            "restype" | "contenttype" => RuleAction::ResponseType {
                content_type: value.to_string(),
            },

            "rescharset" | "charset" => RuleAction::ResponseCharset {
                charset: value.to_string(),
            },

            "attachment" | "download" => RuleAction::Attachment {
                filename: if value.is_empty() {
                    None
                } else {
                    Some(value.to_string())
                },
            },

            "cache" => RuleAction::Cache {
                policy: value.to_string(),
            },

            // === INJECTION ACTIONS ===
            "htmlappend" | "html" => RuleAction::HtmlAppend {
                content: value.to_string(),
            },

            "htmlprepend" => RuleAction::HtmlPrepend {
                content: value.to_string(),
            },

            "jsappend" | "js" => RuleAction::JsAppend {
                content: value.to_string(),
            },

            "jsprepend" => RuleAction::JsPrepend {
                content: value.to_string(),
            },

            "cssappend" | "css" => RuleAction::CssAppend {
                content: value.to_string(),
            },

            "cssprepend" => RuleAction::CssPrepend {
                content: value.to_string(),
            },

            // === CORS ACTIONS ===
            "reqcors" => {
                let (origin, credentials) = parse_cors_value(value);
                RuleAction::RequestCors {
                    origin,
                    credentials,
                }
            }

            "rescors" | "cors" => parse_response_cors(value)?,

            // === PERFORMANCE ACTIONS ===
            "reqdelay" | "delay" => {
                let ms: u64 = value
                    .parse()
                    .map_err(|_| PostGateError::RuleParse(format!("Invalid delay: {}", value)))?;
                RuleAction::Delay {
                    request_ms: Some(ms),
                    response_ms: None,
                }
            }

            "resdelay" => {
                let ms: u64 = value
                    .parse()
                    .map_err(|_| PostGateError::RuleParse(format!("Invalid delay: {}", value)))?;
                RuleAction::Delay {
                    request_ms: None,
                    response_ms: Some(ms),
                }
            }

            "reqspeed" => {
                let kbps: u64 = value
                    .parse()
                    .map_err(|_| PostGateError::RuleParse(format!("Invalid speed: {}", value)))?;
                RuleAction::Speed {
                    request_kbps: Some(kbps),
                    response_kbps: None,
                }
            }

            "resspeed" => {
                let kbps: u64 = value
                    .parse()
                    .map_err(|_| PostGateError::RuleParse(format!("Invalid speed: {}", value)))?;
                RuleAction::Speed {
                    request_kbps: None,
                    response_kbps: Some(kbps),
                }
            }

            "speed" => {
                let kbps: u64 = value
                    .parse()
                    .map_err(|_| PostGateError::RuleParse(format!("Invalid speed: {}", value)))?;
                RuleAction::Speed {
                    request_kbps: Some(kbps),
                    response_kbps: Some(kbps),
                }
            }

            // === DEBUGGING/CONTROL ===
            "debug" | "weinre" => RuleAction::Debug {
                name: value.to_string(),
            },

            "plugin" => parse_plugin_action(value)?,

            "log" => RuleAction::Log {
                message: if value.is_empty() {
                    None
                } else {
                    Some(value.to_string())
                },
            },

            "ignore" | "filter" | "skip" => RuleAction::Ignore,

            "enable" => RuleAction::Enable {
                features: parse_feature_list(value),
            },

            "disable" => RuleAction::Disable {
                features: parse_feature_list(value),
            },

            // === PROXY CONFIGURATION ===
            "proxy" | "http-proxy" | "httpproxy" => {
                let (host, port, auth) = parse_proxy_address(value, 80)?;
                RuleAction::HttpProxy { host, port, auth }
            }

            "https-proxy" | "httpsproxy" => {
                let (host, port, auth) = parse_proxy_address(value, 443)?;
                RuleAction::HttpsProxy { host, port, auth }
            }

            "socks" | "socks5" => {
                let (host, port, auth) = parse_proxy_address(value, 1080)?;
                RuleAction::SocksProxy {
                    host,
                    port,
                    version: 5,
                    auth,
                }
            }

            "socks4" => {
                let (host, port, auth) = parse_proxy_address(value, 1080)?;
                RuleAction::SocksProxy {
                    host,
                    port,
                    version: 4,
                    auth,
                }
            }

            // === ADDITIONAL WHISTLE ACTIONS ===
            "jsonbody" | "json" => {
                // A string holds the body text verbatim, for everything that
                // isn't an inline JSON object or array (`{name}`, numbers, …).
                let text = strip_whistle_inline_parens(value.trim());
                let json_value = serde_json::from_str(text)
                    .ok()
                    .filter(|value: &serde_json::Value| value.is_object() || value.is_array())
                    .unwrap_or_else(|| serde_json::Value::String(text.to_string()));
                RuleAction::JsonBody { value: json_value }
            }

            "timeout" => {
                let ms: u64 = value
                    .parse()
                    .map_err(|_| PostGateError::RuleParse(format!("Invalid timeout: {}", value)))?;
                RuleAction::Timeout { ms }
            }

            "delete" => {
                let headers: Vec<String> = value.split(',').map(|s| s.trim().to_string()).collect();
                RuleAction::DeleteHeaders { headers }
            }

            "echo" => RuleAction::Echo,

            "mock" => RuleAction::Mock { path: value.into() },

            "reqprepend" => RuleAction::RequestPrepend {
                content: value.to_string(),
            },

            "reqappend" => RuleAction::RequestAppend {
                content: value.to_string(),
            },

            "resprepend" => RuleAction::ResponsePrepend {
                content: value.to_string(),
            },

            "resappend" => RuleAction::ResponseAppend {
                content: value.to_string(),
            },

            "reqwrite" => RuleAction::RequestWrite {
                path: value.to_string(),
                raw: false,
            },

            "reqwriteraw" => RuleAction::RequestWrite {
                path: value.to_string(),
                raw: true,
            },

            "reswrite" => RuleAction::ResponseWrite {
                path: value.to_string(),
                raw: false,
            },

            "reswriteraw" => RuleAction::ResponseWrite {
                path: value.to_string(),
                raw: true,
            },

            "responsefor" => RuleAction::ResponseFor {
                value: value.to_string(),
            },

            "style" | "rule" | "pipe" | "pac" | "https2http-proxy" | "http2https-proxy"
            | "internal-proxy" | "rulesfile" | "rulefile" | "rulescript" | "rulescripts"
            | "reqscript" | "reqrules" | "resscript" | "resrules" | "framescript" | "trailers"
            | "cipher" | "tlsoptions" | "snicallback" | "xproxy" | "xhttp-proxy"
            | "xhttps-proxy" | "xsocks" | "rawfile" | "xrawfile" | "tpl" | "xtpl" => {
                RuleAction::Unsupported {
                    protocol: protocol.to_string(),
                    value: value.to_string(),
                }
            }

            _ => {
                tracing::warn!("Unsupported or unknown action protocol: {}", protocol);
                RuleAction::Unsupported {
                    protocol: protocol.to_string(),
                    value: value.to_string(),
                }
            }
        };

        return Ok(Some(action));
    }

    // Bare address: `127.0.0.1`, `[::1]:8080`, `localhost:3000`, each optionally
    // followed by a path (`localhost:3000/api`).
    let authority = s.split('/').next().unwrap_or(s);
    let is_host_with_port = authority.rsplit_once(':').is_some_and(|(host, port)| {
        !host.is_empty()
            && port.parse::<u16>().is_ok()
            && host
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
    });
    if is_host_with_port || is_host_value(authority).is_some() {
        return Ok(Some(RuleAction::Host {
            target: s.to_string(),
        }));
    }

    Ok(None)
}

fn parse_plugin_action(value: &str) -> Result<RuleAction> {
    let (name, query) = value.split_once('?').unwrap_or((value, ""));
    let name = name.trim();
    if name.is_empty() {
        return Err(PostGateError::RuleParse(
            "Plugin rule requires a plugin name".to_string(),
        ));
    }

    let config = if query.is_empty() {
        serde_json::Value::Null
    } else {
        let values = url::form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| {
                (
                    key.into_owned(),
                    serde_json::Value::String(value.into_owned()),
                )
            })
            .collect();
        serde_json::Value::Object(values)
    };

    Ok(RuleAction::Plugin {
        name: name.to_string(),
        config,
    })
}

// =============================================================================
// Tokenizer
// =============================================================================

/// Split action string respecting quotes and JSON braces
fn split_action_string(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut quote_char = '"';
    let mut escaped = false;
    let mut brace_depth: usize = 0;
    let mut bracket_depth: usize = 0;
    let mut paren_depth: usize = 0;

    for (idx, ch) in s.char_indices() {
        if in_quotes {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == quote_char {
                in_quotes = false;
            }
            continue;
        }
        // An escaped bracket in a regex isn't an opening one.
        if escaped {
            escaped = false;
            if !ch.is_whitespace() {
                current.push(ch);
                continue;
            }
        } else if ch == '\\' {
            escaped = true;
            current.push(ch);
            continue;
        }
        let top_level = brace_depth == 0 && bracket_depth == 0 && paren_depth == 0;
        if ch == '#' && top_level && current.is_empty() {
            break; // trailing comment
        }
        match ch {
            // An apostrophe in plain text (`don't`) must not swallow the rest of
            // the line, so a quote needs a partner.
            '"' | '\'' | '`' if s[idx + 1..].contains(ch) => {
                in_quotes = true;
                quote_char = ch;
                current.push(ch);
            }
            '{' => {
                brace_depth += 1;
                current.push(ch);
            }
            '}' => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(ch);
            }
            '[' => {
                bracket_depth += 1;
                current.push(ch);
            }
            ']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                current.push(ch);
            }
            '(' => {
                paren_depth += 1;
                current.push(ch);
            }
            ')' => {
                paren_depth = paren_depth.saturating_sub(1);
                current.push(ch);
            }
            ' ' | '\t' if brace_depth == 0 && bracket_depth == 0 && paren_depth == 0 => {
                if !current.is_empty() {
                    parts.push(current.clone());
                    current.clear();
                }
            }
            _ => {
                current.push(ch);
            }
        }
    }

    if !current.is_empty() {
        parts.push(current);
    }

    parts
}

// =============================================================================
// Helper Parsers
// =============================================================================

/// `{name}` / `` `{name}` `` when that is the whole value, so that the content can
/// be looked up when the rule is applied.
pub(crate) fn whole_value_ref(s: &str) -> Option<String> {
    let trimmed = s.trim();
    let inner = trimmed
        .strip_prefix("`{")
        .and_then(|r| r.strip_suffix("}`"))
        .or_else(|| trimmed.strip_prefix('{').and_then(|r| r.strip_suffix('}')))?;
    (!inner.is_empty()
        && inner
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')))
    .then(|| trimmed.to_string())
}

/// Split `a=1&b=2`, `a: 1, b: 2` or one-per-line pairs.
///
/// Header values may contain commas and ampersands themselves
/// (`Cache-Control: no-cache, no-store`), so a separator only counts when
/// another pair in the same style follows it.
fn split_pairs(line: &str) -> Vec<&str> {
    let assign = line.find(['=', ':']).map(|idx| line.as_bytes()[idx]);
    let starts_pair = |rest: &str| {
        let rest = rest.trim_start();
        let (rest, signed) = match rest.strip_prefix(['-', '+']) {
            Some(rest) => (rest, true),
            None => (rest, false),
        };
        let name_len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || "-_.!$%*^~".contains(c)))
            .unwrap_or(rest.len());
        if name_len == 0 {
            return false;
        }
        let after = rest[name_len..].trim_start();
        after.as_bytes().first().copied() == assign
            || (signed && (after.is_empty() || after.starts_with([',', '&'])))
    };

    let mut parts = Vec::new();
    let mut start = 0;
    for (idx, ch) in line.char_indices() {
        let separates = ch == ',' || (ch == '&' && assign != Some(b':'));
        if separates && starts_pair(&line[idx + 1..]) {
            parts.push(&line[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&line[start..]);
    parts
}

/// Strip Whistle inline value parentheses `(content)` only when the opening `(`
/// at byte 0 balances at the final byte (so `(a)->(b)` is preserved untouched).
pub(crate) fn strip_whistle_inline_parens(s: &str) -> &str {
    if !(s.starts_with('(') && s.ends_with(')') && s.len() >= 2) {
        return s;
    }
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && idx + ch.len_utf8() < s.len() {
                    return s;
                }
            }
            _ => {}
        }
    }
    if depth == 0 {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// Parse header modifications from JSON, `{value_ref}`, `{k: v}`, or `key=value` format
pub(crate) fn parse_header_modifications(s: &str) -> Result<HeaderModifications> {
    let trimmed = strip_whistle_inline_parens(s.trim()).trim();
    if trimmed.starts_with('{') {
        if let Ok(json) = serde_json::from_str::<HashMap<String, serde_json::Value>>(trimmed) {
            let mut modifications = HeaderModifications::default();
            for (key, value) in json {
                match value {
                    serde_json::Value::Null => {
                        modifications.remove.push(key);
                    }
                    serde_json::Value::String(v) => {
                        modifications.set.insert(key, v);
                    }
                    _ => {
                        modifications.set.insert(key, value.to_string());
                    }
                }
            }
            return Ok(modifications);
        }
    }

    let mut modifications = HeaderModifications::default();
    let body = if let Some(inner) = trimmed.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
        let inner_trimmed = inner.trim();
        if !inner_trimmed.is_empty()
            && !inner_trimmed.contains([':', '=', ',', '\n', ' ', '\t'])
        {
            modifications.value_refs.push(trimmed.to_string());
            return Ok(modifications);
        }
        inner_trimmed
    } else if let Some(inner) = trimmed.strip_prefix("`{").and_then(|r| r.strip_suffix("}`")) {
        if !inner.trim().is_empty() {
            modifications.value_refs.push(trimmed.to_string());
            return Ok(modifications);
        }
        trimmed
    } else {
        trimmed
    };

    for pair in body.lines().flat_map(split_pairs) {
        let pair = pair.trim().trim_end_matches(',').trim_end();
        if pair.is_empty() || pair.starts_with('#') {
            continue;
        }
        if let Some(stripped) = pair.strip_prefix('-') {
            modifications.remove.push(stripped.trim().to_string());
        } else if let Some(rest) = pair.strip_prefix('+') {
            if let Some(idx) = rest.find(['=', ':']) {
                let key = rest[..idx].trim().to_string();
                let value = rest[idx + 1..].trim().to_string();
                modifications.append.insert(key, value);
            }
        } else if let Some(idx) = pair.find(['=', ':']) {
            let key = pair[..idx].trim().to_string();
            let value = pair[idx + 1..].trim().to_string();
            modifications.set.insert(key, value);
        }
    }

    Ok(modifications)
}

/// Parse body content from string
fn parse_body_content(s: &str) -> Result<BodyContent> {
    let s = strip_whistle_inline_parens(s);
    if s.starts_with('/')
        || s.starts_with("./")
        || s.starts_with("~/")
        || s.starts_with("http://")
        || s.starts_with("https://")
    {
        return Ok(BodyContent::File { path: s.into() });
    }
    if s.starts_with('{') || s.starts_with('[') {
        if let Ok(value) = serde_json::from_str(s) {
            return Ok(BodyContent::Json { value });
        }
    }
    if let Some(stripped) = s.strip_prefix("base64:") {
        return Ok(BodyContent::Base64 {
            data: stripped.to_string(),
        });
    }
    if s.is_empty() || s == "empty" {
        return Ok(BodyContent::Empty);
    }
    Ok(BodyContent::Text {
        content: s.to_string(),
        content_type: "text/plain".to_string(),
    })
}

fn parse_feature_list(value: &str) -> Vec<String> {
    value
        .split([',', '|'])
        .map(str::trim)
        .filter(|feature| !feature.is_empty())
        .map(|feature| feature.to_ascii_lowercase())
        .collect()
}

/// Parse URL parameter modifications
pub(crate) fn parse_url_param_modifications(s: &str) -> Result<UrlParamModifications> {
    let mut modifications = UrlParamModifications::default();
    if let Some(name) = whole_value_ref(s) {
        modifications.value_refs.push(name);
        return Ok(modifications);
    }
    let s = strip_whistle_inline_parens(s.trim()).trim();

    if s.starts_with('{') {
        if let Ok(json) = serde_json::from_str::<HashMap<String, serde_json::Value>>(s) {
            for (key, value) in json {
                match value {
                    serde_json::Value::Null => {
                        modifications.remove.push(key);
                    }
                    serde_json::Value::String(v) => {
                        modifications.set.insert(key, v);
                    }
                    _ => {
                        modifications.set.insert(key, value.to_string());
                    }
                }
            }
            return Ok(modifications);
        }
    }

    for pair in s.split(['&', '\n']) {
        let pair = pair.trim();
        if let Some(stripped) = pair.strip_prefix('-') {
            modifications.remove.push(stripped.to_string());
        } else if let Some(rest) = pair.strip_prefix('+') {
            if let Some(idx) = rest.find('=') {
                let key = rest[..idx].to_string();
                let value = rest[idx + 1..].to_string();
                modifications.append.insert(key, value);
            }
        } else if let Some(idx) = pair.find('=') {
            let key = pair[..idx].to_string();
            let value = pair[idx + 1..].to_string();
            modifications.set.insert(key, value);
        }
    }

    Ok(modifications)
}

/// Parse `old=new` (several joined by `&`), `/regex/flags=new`, a JSON map, or
/// PostGate's older `old->new` / `old|new` forms.
///
/// `{name}` is returned as a pair with an empty replacement; the applicator
/// looks it up and parses the content.
pub(crate) fn parse_replace_pairs(s: &str) -> Result<Vec<(String, String)>> {
    if let Some(name) = whole_value_ref(s) {
        return Ok(vec![(name, String::new())]);
    }
    let s = strip_whistle_inline_parens(s.trim());
    if s.starts_with('{') {
        if let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(s) {
            return Ok(map
                .into_iter()
                .map(|(pattern, value)| match value {
                    serde_json::Value::String(value) => (pattern, value),
                    serde_json::Value::Null => (pattern, String::new()),
                    other => (pattern, other.to_string()),
                })
                .collect());
        }
    }

    let pairs = if s.contains("->") {
        parse_replace_pair(s, &["->"]).map(|pair| vec![pair])
    } else {
        s.split(['&', '\n'])
            .filter(|part| !part.trim().is_empty())
            .map(|part| parse_replace_pair(part, &["="]))
            .collect::<Option<Vec<_>>>()
            .filter(|pairs| !pairs.is_empty())
            .or_else(|| parse_replace_pair(s, &["=", "|"]).map(|pair| vec![pair]))
    };
    pairs.ok_or_else(|| {
        PostGateError::RuleParse(format!("Invalid replacement, expected old=new: {s}"))
    })
}

fn parse_replace_pair(s: &str, separators: &[&str]) -> Option<(String, String)> {
    for separator in separators {
        // The separator may also occur inside a `/regex/`, so prefer the
        // position that leaves a complete regex literal on the left.
        let split = s
            .starts_with('/')
            .then(|| {
                s.match_indices(separator)
                    .find(|(idx, _)| is_delimited_regex(&s[..*idx]))
            })
            .flatten()
            .map(|(idx, _)| idx)
            .or_else(|| s.find(separator));
        match split {
            Some(idx) if idx > 0 => {
                return Some((
                    s[..idx].to_string(),
                    s[idx + separator.len()..].to_string(),
                ));
            }
            _ => {}
        }
    }
    None
}

/// Parse auth string (username:password)
fn parse_auth(s: &str) -> Result<(String, String)> {
    let s = strip_whistle_inline_parens(s.trim());
    if s.is_empty() {
        return Err(PostGateError::RuleParse(
            "Invalid auth, expected username:password".to_string(),
        ));
    }
    let (username, password) = s.split_once(':').unwrap_or((s, ""));
    Ok((username.to_string(), password.to_string()))
}

/// Parse simple cookies (key=value format)
pub(crate) fn parse_simple_cookies(s: &str) -> Result<HashMap<String, String>> {
    let s = strip_whistle_inline_parens(s.trim()).trim();
    let mut cookies = HashMap::new();

    if s.starts_with('{') {
        if let Ok(json) = serde_json::from_str::<HashMap<String, String>>(s) {
            return Ok(json);
        }
    }

    for pair in split_cookies(s) {
        if let Some((key, value)) = pair.split_once('=').or_else(|| pair.split_once(':')) {
            cookies.insert(key.trim().to_string(), value.trim().to_string());
        }
    }

    Ok(cookies)
}

/// Parse response cookies with options
pub(crate) fn parse_response_cookies(s: &str) -> Result<HashMap<String, CookieOptions>> {
    let s = strip_whistle_inline_parens(s.trim()).trim();
    let mut cookies = HashMap::new();

    if s.starts_with('{') {
        if let Ok(json) = serde_json::from_str::<HashMap<String, CookieOptions>>(s) {
            return Ok(json);
        }
        if let Ok(json) = serde_json::from_str::<HashMap<String, String>>(s) {
            for (key, value) in json {
                cookies.insert(
                    key,
                    CookieOptions {
                        value,
                        path: None,
                        domain: None,
                        max_age: None,
                        secure: false,
                        http_only: false,
                        same_site: None,
                    },
                );
            }
            return Ok(cookies);
        }
    }

    // `name=value; Path=/; HttpOnly`: attributes belong to the cookie before them.
    let mut current: Option<String> = None;
    for pair in split_cookies(s) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (key, value) = (key.trim(), value.trim());
        let cookie = current.as_ref().and_then(|name| cookies.get_mut(name));
        match (key.to_ascii_lowercase().as_str(), cookie) {
            ("path", Some(cookie)) => cookie.path = Some(value.to_string()),
            ("domain", Some(cookie)) => cookie.domain = Some(value.to_string()),
            ("max-age", Some(cookie)) => cookie.max_age = value.parse().ok(),
            ("samesite", Some(cookie)) => cookie.same_site = Some(value.to_string()),
            ("secure", Some(cookie)) => cookie.secure = true,
            ("httponly", Some(cookie)) => cookie.http_only = true,
            _ if pair.contains('=') => {
                current = Some(key.to_string());
                cookies.insert(
                    key.to_string(),
                    CookieOptions {
                        value: value.to_string(),
                        path: None,
                        domain: None,
                        max_age: None,
                        secure: false,
                        http_only: false,
                        same_site: None,
                    },
                );
            }
            _ => {}
        }
    }

    Ok(cookies)
}

fn split_cookies(s: &str) -> impl Iterator<Item = &str> {
    let separators: &[char] = if s.contains([';', '\n']) {
        &[';', '\n']
    } else {
        &['&']
    };
    s.split(separators).map(str::trim).filter(|s| !s.is_empty())
}

/// Parse CORS value for request CORS
fn parse_cors_value(s: &str) -> (Option<String>, bool) {
    if s == "*" || s.is_empty() {
        return (Some("*".to_string()), true);
    }
    if s.contains("credentials") {
        let origin = s.replace("credentials", "").trim().to_string();
        return (
            if origin.is_empty() {
                Some("*".to_string())
            } else {
                Some(origin)
            },
            true,
        );
    }
    (Some(s.to_string()), false)
}

/// Parse response CORS options
///
/// `*` allows every origin, `enable` allows the requesting origin including
/// cookies. Browsers reject credentials combined with `*`.
fn parse_response_cors(s: &str) -> Result<RuleAction> {
    let s = strip_whistle_inline_parens(s.trim());
    if s == "*" || s.is_empty() {
        return Ok(RuleAction::ResponseCors {
            origin: Some("*".to_string()),
            methods: Some("GET,POST,PUT,DELETE,OPTIONS,PATCH".to_string()),
            headers: Some("*".to_string()),
            credentials: false,
            max_age: Some(86400),
        });
    }

    if s.starts_with('{') {
        #[derive(Deserialize)]
        struct CorsOptions {
            origin: Option<String>,
            methods: Option<String>,
            headers: Option<String>,
            credentials: Option<bool>,
            #[serde(rename = "maxAge")]
            max_age: Option<u64>,
        }

        if let Ok(opts) = serde_json::from_str::<CorsOptions>(s) {
            return Ok(RuleAction::ResponseCors {
                origin: opts.origin,
                methods: opts.methods,
                headers: opts.headers,
                credentials: opts.credentials.unwrap_or(false),
                max_age: opts.max_age,
            });
        }
    }

    Ok(RuleAction::ResponseCors {
        origin: Some(s.to_string()),
        methods: Some("GET,POST,PUT,DELETE,OPTIONS,PATCH".to_string()),
        headers: Some("*".to_string()),
        credentials: true,
        max_age: Some(86400),
    })
}

/// Parse proxy address (host:port, [ipv6]:port, or user:pass@host:port)
fn parse_proxy_address(s: &str, default_port: u16) -> Result<(String, u16, Option<ProxyAuth>)> {
    let s = s.trim().trim_end_matches('/');
    let (auth, host_port) = if s.contains('@') {
        let parts: Vec<&str> = s.rsplitn(2, '@').collect();
        let auth_str = parts[1];
        let (username, password) = parse_auth(auth_str)?;
        (Some(ProxyAuth { username, password }), parts[0])
    } else {
        (None, s)
    };

    if let Some(rest) = host_port.strip_prefix('[') {
        if let Some(ipv6) = rest.strip_suffix(']') {
            return Ok((format!("[{}]", ipv6), default_port, auth));
        }
        let Some((ipv6, port_str)) = rest.split_once("]:") else {
            return Err(PostGateError::RuleParse(format!(
                "Invalid IPv6 proxy address, expected [host]:port: {}",
                s
            )));
        };
        let port: u16 = port_str
            .parse()
            .map_err(|_| PostGateError::RuleParse(format!("Invalid port: {}", port_str)))?;
        return Ok((format!("[{}]", ipv6), port, auth));
    }

    if !host_port.is_empty() && !host_port.contains(':') {
        return Ok((host_port.to_string(), default_port, auth));
    }
    let parts: Vec<&str> = host_port.rsplitn(2, ':').collect();
    if parts.len() != 2 || parts[1].is_empty() {
        return Err(PostGateError::RuleParse(format!(
            "Invalid proxy address, expected host:port: {}",
            s
        )));
    }

    let port: u16 = parts[0]
        .parse()
        .map_err(|_| PostGateError::RuleParse(format!("Invalid port: {}", parts[0])))?;

    Ok((parts[1].to_string(), port, auth))
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_rule() {
        let rules = parse_rules("example.com host://127.0.0.1:8080").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(rules[0].pattern, Pattern::Domain(_)));
        assert!(matches!(rules[0].actions[0], RuleAction::Host { .. }));
    }

    #[test]
    fn test_parse_wildcard_rule() {
        let rules = parse_rules("*.example.com statusCode://404").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(rules[0].pattern, Pattern::Wildcard(_)));
    }

    #[test]
    fn test_parse_regex_rule() {
        let rules = parse_rules("^https://.*\\.example\\.com$ host://localhost:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(rules[0].pattern, Pattern::Regex(_)));
    }

    #[test]
    fn test_parse_regex_slash_format() {
        let rules = parse_rules("/api\\/v[0-9]+/ host://localhost:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(rules[0].pattern, Pattern::Regex(_)));
    }

    #[test]
    fn test_comment_handling() {
        let content = r#"
# This is a comment
example.com host://127.0.0.1
//example.com/api host://localhost:3000
"#;
        let rules = parse_rules(content).unwrap();
        // # comment is skipped, // is NOT a comment (it's a no-schema pattern)
        assert_eq!(rules.len(), 2);
        // Second rule should be a NoSchema pattern
        assert!(matches!(rules[1].pattern, Pattern::NoSchema { .. }));
    }

    #[test]
    fn test_parse_method_filter() {
        let rules = parse_rules("example.com m:GET,POST host://127.0.0.1").unwrap();
        assert_eq!(rules.len(), 1);
        let filters = rules[0].filters.as_ref().unwrap();
        assert_eq!(filters.methods, vec!["GET", "POST"]);
    }

    #[test]
    fn test_parse_cors() {
        let rules = parse_rules("*.api.com resCors://*").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(
            rules[0].actions[0],
            RuleAction::ResponseCors { .. }
        ));
    }

    #[test]
    fn test_parse_delay() {
        let rules = parse_rules("slow.api.com reqDelay://1000 resDelay://500").unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].actions.len(), 2);
    }

    #[test]
    fn test_parse_header_json() {
        let rules =
            parse_rules(r#"example.com resHeaders://{"Content-Type":"application/json"}"#).unwrap();
        assert_eq!(rules.len(), 1);
        if let RuleAction::ResponseHeaders { modifications } = &rules[0].actions[0] {
            assert_eq!(
                modifications.set.get("Content-Type").unwrap(),
                "application/json"
            );
        } else {
            panic!("Expected ResponseHeaders action");
        }
    }

    #[test]
    fn test_parse_proxy() {
        let rules = parse_rules("*.internal.com proxy://127.0.0.1:8888").unwrap();
        assert_eq!(rules.len(), 1);
        if let RuleAction::HttpProxy { host, port, .. } = &rules[0].actions[0] {
            assert_eq!(host, "127.0.0.1");
            assert_eq!(*port, 8888);
        } else {
            panic!("Expected HttpProxy action");
        }
    }

    #[test]
    fn test_parse_plugin_rule_config() {
        let rules =
            parse_rules("api.example.com plugin://mock-api?mode=fixture&message=hello%20world")
                .unwrap();

        match &rules[0].actions[0] {
            RuleAction::Plugin { name, config } => {
                assert_eq!(name, "mock-api");
                assert_eq!(config["mode"], "fixture");
                assert_eq!(config["message"], "hello world");
            }
            action => panic!("Expected plugin action, got {action:?}"),
        }
    }

    #[test]
    fn test_parse_url_params() {
        let rules = parse_rules(r#"api.com urlParams://{"debug":"true","cache":null}"#).unwrap();
        assert_eq!(rules.len(), 1);
        if let RuleAction::UrlParams { modifications } = &rules[0].actions[0] {
            assert_eq!(modifications.set.get("debug").unwrap(), "true");
            assert!(modifications.remove.contains(&"cache".to_string()));
        } else {
            panic!("Expected UrlParams action");
        }
    }

    #[test]
    fn test_parse_merge_and_cache_protocols() {
        let rules = parse_rules(
            r#"api.com params://debug=true resMerge://({"nested":{"enabled":true}}) cache://60"#,
        )
        .unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(
            rules[0].actions[0],
            RuleAction::RequestMerge { .. }
        ));
        assert!(matches!(
            rules[0].actions[1],
            RuleAction::ResponseMerge { .. }
        ));
        assert!(matches!(rules[0].actions[2], RuleAction::Cache { .. }));
    }

    #[test]
    fn test_parse_additional_whistle_protocols() {
        let rules = parse_rules(
            "example.com reqType://application/json reqCharset://utf-8 reqWrite:///tmp/req.bin reqWriteRaw:///tmp/req.raw resWrite:///tmp/res.bin resWriteRaw:///tmp/res.raw responseFor://client",
        )
        .unwrap();
        assert_eq!(rules.len(), 1);

        assert!(matches!(
            rules[0].actions[0],
            RuleAction::RequestType { ref content_type } if content_type == "application/json"
        ));
        assert!(matches!(
            rules[0].actions[1],
            RuleAction::RequestCharset { ref charset } if charset == "utf-8"
        ));
        assert!(matches!(
            rules[0].actions[2],
            RuleAction::RequestWrite { ref path, raw: false } if path == "/tmp/req.bin"
        ));
        assert!(matches!(
            rules[0].actions[3],
            RuleAction::RequestWrite { ref path, raw: true } if path == "/tmp/req.raw"
        ));
        assert!(matches!(
            rules[0].actions[4],
            RuleAction::ResponseWrite { ref path, raw: false } if path == "/tmp/res.bin"
        ));
        assert!(matches!(
            rules[0].actions[5],
            RuleAction::ResponseWrite { ref path, raw: true } if path == "/tmp/res.raw"
        ));
        assert!(matches!(
            rules[0].actions[6],
            RuleAction::ResponseFor { ref value } if value == "client"
        ));
    }

    #[test]
    fn test_parse_enable_disable_feature_lists_with_pipes() {
        let rules =
            parse_rules("example.com enable://forceReqWrite|forceResWrite disable://capture,abort")
                .unwrap();
        assert_eq!(rules.len(), 1);

        assert!(matches!(
            &rules[0].actions[0],
            RuleAction::Enable { features }
                if features == &vec!["forcereqwrite".to_string(), "forcereswrite".to_string()]
        ));
        assert!(matches!(
            &rules[0].actions[1],
            RuleAction::Disable { features }
                if features == &vec!["capture".to_string(), "abort".to_string()]
        ));
    }

    #[test]
    fn test_parse_unsupported_protocols_are_preserved() {
        let rules = parse_rules("example.com style://foo unknownThing://bar").unwrap();
        assert_eq!(rules.len(), 1);

        assert!(matches!(
            rules[0].actions[0],
            RuleAction::Unsupported { ref protocol, ref value }
                if protocol == "style" && value == "foo"
        ));
        assert!(matches!(
            rules[0].actions[1],
            RuleAction::Unsupported { ref protocol, ref value }
                if protocol == "unknownthing" && value == "bar"
        ));
    }

    #[test]
    fn test_url_pattern_keeps_query() {
        // The query is part of the pattern, so `?q=1` and `?q=2` are different
        // rules.
        let rules = parse_rules("https://example.com/api?q=1 host://127.0.0.1:3000").unwrap();
        assert_eq!(rules.len(), 1);
        if let Pattern::Url {
            protocol,
            host,
            path,
        } = &rules[0].pattern
        {
            assert_eq!(protocol.as_deref(), Some("https"));
            assert_eq!(host, "example.com");
            assert_eq!(path.as_deref(), Some("/api?q=1"));
        } else {
            panic!("Expected Url pattern, got {:?}", rules[0].pattern);
        }
    }

    #[test]
    fn test_url_pattern_with_hash_is_stripped() {
        let rules = parse_rules("https://example.com/api#section host://127.0.0.1:3000").unwrap();
        assert_eq!(rules.len(), 1);
        if let Pattern::Url {
            protocol,
            host,
            path,
        } = &rules[0].pattern
        {
            assert_eq!(protocol.as_deref(), Some("https"));
            assert_eq!(host, "example.com");
            assert_eq!(path.as_deref(), Some("/api"));
        } else {
            panic!("Expected Url pattern, got {:?}", rules[0].pattern);
        }
    }

    #[test]
    fn test_no_schema_pattern_keeps_query() {
        let rules = parse_rules("//example.com/api?q=1 host://127.0.0.1:3000").unwrap();
        assert_eq!(rules.len(), 1);
        if let Pattern::NoSchema { host, path } = &rules[0].pattern {
            assert_eq!(host, "example.com");
            assert_eq!(path.as_deref(), Some("/api?q=1"));
        } else {
            panic!("Expected NoSchema pattern, got {:?}", rules[0].pattern);
        }
    }

    #[test]
    fn test_url_pattern_matches_request_with_query() {
        use crate::rules::types::Pattern;
        let pattern = Pattern::Url {
            protocol: Some("https".to_string()),
            host: "example.com".to_string(),
            path: Some("/api".to_string()),
        };
        // Rule path is /api, request has query — should still match
        assert!(pattern.matches("https://example.com/api?q=1"));
        assert!(pattern.matches("https://example.com/api#hash"));
        assert!(pattern.matches("https://example.com/api/users?q=1"));
    }

    #[test]
    fn test_parse_url_to_url_proxy() {
        let rules =
            parse_rules("https://v.qq.com/biu/u/history/ http://127.0.0.1:3000/browser").unwrap();
        assert_eq!(rules.len(), 1);
        if let RuleAction::Host { target } = &rules[0].actions[0] {
            assert_eq!(target, "http://127.0.0.1:3000/browser");
        } else {
            panic!("Expected Host action, got {:?}", rules[0].actions[0]);
        }
    }

    #[test]
    fn test_parse_bare_https_url() {
        let rules = parse_rules("example.com https://proxy.example.com/api").unwrap();
        assert_eq!(rules.len(), 1);
        if let RuleAction::Host { target } = &rules[0].actions[0] {
            assert_eq!(target, "https://proxy.example.com/api");
        } else {
            panic!("Expected Host action");
        }
    }

    #[test]
    fn test_include_filter_with_regex_flags() {
        let rules = parse_rules(
            r#"v.qq.com localhost:8080 includeFilter:///https?:\/\/v.qq.com\/(@|packages|common|node_modules|src|x\/(cover|page|skeleton)|__vite_hmr)/i"#
        ).unwrap();
        assert_eq!(rules.len(), 1);
        let rule = &rules[0];

        assert!(matches!(&rule.pattern, Pattern::Domain(d) if d == "v.qq.com"));

        let filters = rule.filters.as_ref().expect("Filters should be present");
        assert_eq!(filters.include.len(), 1);

        let headers = HashMap::new();

        assert!(
            filters.matches(
                "GET",
                "https",
                443,
                &headers,
                "https://v.qq.com/x/cover/mzc00200rgazpwa/h4102454htt.html"
            ),
            "includeFilter should match /x/cover/ URL"
        );
        assert!(
            filters.matches(
                "GET",
                "https",
                443,
                &headers,
                "https://v.qq.com/x/page/something"
            ),
            "includeFilter should match /x/page/ URL"
        );
        assert!(
            !filters.matches(
                "GET",
                "https",
                443,
                &headers,
                "https://v.qq.com/other/stuff.html"
            ),
            "includeFilter should NOT match unrelated path"
        );
    }

    #[test]
    fn test_include_filter_case_insensitive() {
        let rules =
            parse_rules(r#"example.com host://localhost:3000 includeFilter:///api/i"#).unwrap();
        assert_eq!(rules.len(), 1);
        let filters = rules[0]
            .filters
            .as_ref()
            .expect("Filters should be present");

        let headers = HashMap::new();

        assert!(filters.matches(
            "GET",
            "https",
            443,
            &headers,
            "https://example.com/API/users"
        ));
        assert!(filters.matches(
            "GET",
            "https",
            443,
            &headers,
            "https://example.com/api/users"
        ));
    }

    #[test]
    fn test_regex_pattern_with_flags() {
        let rules = parse_rules(r#"/example\.com/i host://localhost:3000"#).unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(&rules[0].pattern, Pattern::Regex(_)));
    }

    // === New tests for whistle alignment ===

    #[test]
    fn test_exact_pattern_dollar_prefix() {
        let rules = parse_rules("$https://example.com/exact statusCode://404").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(&rules[0].pattern, Pattern::Exact(s) if s == "https://example.com/exact"));
    }

    #[test]
    fn test_negative_pattern() {
        let rules = parse_rules("!example.com host://other.com").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(rules[0].negated);
        assert!(matches!(&rules[0].pattern, Pattern::Domain(d) if d == "example.com"));
    }

    #[test]
    fn test_port_pattern() {
        let rules = parse_rules(":8080 host://localhost:3000").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(&rules[0].pattern, Pattern::Port(8080)));
    }

    #[test]
    fn test_no_schema_pattern() {
        let rules = parse_rules("//example.com/api host://localhost").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(&rules[0].pattern, Pattern::NoSchema { .. }));
    }

    #[test]
    fn test_dot_suffix_pattern() {
        let rules = parse_rules(".json file:///mock.json").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(&rules[0].pattern, Pattern::Regex(_)));
        // Should match URLs ending in .json
        assert!(rules[0].pattern.matches("https://api.com/data.json"));
        assert!(!rules[0].pattern.matches("https://api.com/data.jsonp"));
    }

    #[test]
    fn test_body_remote_http_resource_parses_as_file_content() {
        let rules = parse_rules("example.com resBody://https://assets.example/mock.json").unwrap();
        assert_eq!(rules.len(), 1);
        match &rules[0].actions[0] {
            RuleAction::ResponseBody {
                content: BodyContent::File { path },
            } => assert_eq!(path.to_string_lossy(), "https://assets.example/mock.json"),
            other => panic!("Expected remote resBody file content, got {:?}", other),
        }
    }

    #[test]
    fn test_reverse_syntax() {
        let rules = parse_rules("host://127.0.0.1:8080 example.com").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(&rules[0].pattern, Pattern::Domain(d) if d == "example.com"));
        if let RuleAction::Host { target } = &rules[0].actions[0] {
            assert_eq!(target, "127.0.0.1:8080");
        } else {
            panic!("Expected Host action");
        }
    }

    #[test]
    fn test_reverse_syntax_multiple_patterns() {
        let rules = parse_rules("host://127.0.0.1:8080 example.com test.com").unwrap();
        assert_eq!(rules.len(), 2);
        assert!(matches!(&rules[0].pattern, Pattern::Domain(d) if d == "example.com"));
        assert!(matches!(&rules[1].pattern, Pattern::Domain(d) if d == "test.com"));
    }

    #[test]
    fn test_reverse_syntax_known_whistle_protocols_are_not_patterns() {
        let rules = parse_rules(
            "hosts://127.0.0.1 xhost://127.0.0.2 reqMerge://debug=true headerReplace://x-a=b example.com",
        )
        .unwrap();
        assert_eq!(rules.len(), 4);
        assert!(rules
            .iter()
            .all(|rule| matches!(&rule.pattern, Pattern::Domain(d) if d == "example.com")));
        assert!(matches!(rules[0].actions[0], RuleAction::Host { .. }));
        assert!(matches!(rules[1].actions[0], RuleAction::Host { .. }));
        assert!(matches!(
            rules[2].actions[0],
            RuleAction::RequestMerge { .. }
        ));
        assert!(matches!(
            rules[3].actions[0],
            RuleAction::ResponseHeaders { .. }
        ));
    }

    #[test]
    fn test_filter_protocol_format() {
        let rules = parse_rules("example.com filter://m:GET host://localhost").unwrap();
        assert_eq!(rules.len(), 1);
        let filters = rules[0]
            .filters
            .as_ref()
            .expect("Filters should be present");
        assert_eq!(filters.methods, vec!["GET"]);
    }

    #[test]
    fn test_filter_regex_protocol_format() {
        let rules = parse_rules("example.com filter:///api/i host://localhost").unwrap();
        assert_eq!(rules.len(), 1);
        let filters = rules[0]
            .filters
            .as_ref()
            .expect("Filters should be present");
        assert_eq!(filters.include.len(), 1);
    }

    #[test]
    fn test_protocol_alias_skip() {
        let rules = parse_rules("example.com skip://").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(rules[0].actions[0], RuleAction::Ignore));
    }

    #[test]
    fn test_protocol_alias_download() {
        let rules = parse_rules("example.com/file.pdf download://report.pdf").unwrap();
        assert_eq!(rules.len(), 1);
        if let RuleAction::Attachment { filename } = &rules[0].actions[0] {
            assert_eq!(filename.as_deref(), Some("report.pdf"));
        } else {
            panic!("Expected Attachment action");
        }
    }

    #[test]
    fn test_protocol_alias_urlreplace() {
        let rules = parse_rules("example.com urlReplace:///old->new").unwrap();
        assert_eq!(rules.len(), 1);
        assert!(matches!(
            rules[0].actions[0],
            RuleAction::PathReplace { .. }
        ));
    }

    #[test]
    fn test_ipv6_host() {
        let rules = parse_rules("example.com [::1]:8080").unwrap();
        assert_eq!(rules.len(), 1);
        if let RuleAction::Host { target } = &rules[0].actions[0] {
            assert_eq!(target, "[::1]:8080");
        } else {
            panic!("Expected Host action, got {:?}", rules[0].actions[0]);
        }
    }

    #[test]
    fn test_localhost_host_action() {
        let rules = parse_rules("v.qq.com localhost:8080").unwrap();
        assert_eq!(rules.len(), 1);
        if let RuleAction::Host { target } = &rules[0].actions[0] {
            assert_eq!(target, "localhost:8080");
        } else {
            panic!("Expected Host action");
        }
    }

    #[test]
    fn test_bare_host_path_parsed_as_no_schema() {
        // Patterns like vm.gtimg.cn/path should be NoSchema, not Exact
        let rules = parse_rules(
            "vm.gtimg.cn/thumbplayer/core/1.63.2/txhlsjs-kernel.js https://vm.gtimg.cn/thumbplayer/canary/vsite-ssr/core/1.63.2-next.2/txhlsjs-kernel.js"
        ).unwrap();
        assert_eq!(rules.len(), 1);
        if let Pattern::NoSchema { host, path } = &rules[0].pattern {
            assert_eq!(host, "vm.gtimg.cn");
            assert_eq!(
                path.as_deref(),
                Some("/thumbplayer/core/1.63.2/txhlsjs-kernel.js")
            );
        } else {
            panic!("Expected NoSchema pattern, got {:?}", rules[0].pattern);
        }
        // The action should be Host with the full target URL
        if let RuleAction::Host { target } = &rules[0].actions[0] {
            assert_eq!(
                target,
                "https://vm.gtimg.cn/thumbplayer/canary/vsite-ssr/core/1.63.2-next.2/txhlsjs-kernel.js"
            );
        } else {
            panic!("Expected Host action");
        }
    }

    #[test]
    fn test_bare_host_path_matches_any_protocol() {
        // vm.gtimg.cn/path should match both http:// and https:// URLs
        let rules = parse_rules(
            "vm.gtimg.cn/thumbplayer/core/1.63.2/txhlsjs-kernel.js https://vm.gtimg.cn/thumbplayer/canary/vsite-ssr/core/1.63.2-next.2/txhlsjs-kernel.js"
        ).unwrap();
        let pattern = &rules[0].pattern;
        assert!(
            pattern.matches("https://vm.gtimg.cn/thumbplayer/core/1.63.2/txhlsjs-kernel.js"),
            "Should match https URL"
        );
        assert!(
            pattern.matches("http://vm.gtimg.cn/thumbplayer/core/1.63.2/txhlsjs-kernel.js"),
            "Should match http URL"
        );
        assert!(
            !pattern.matches("https://other.com/thumbplayer/core/1.63.2/txhlsjs-kernel.js"),
            "Should not match different host"
        );
    }

    #[test]
    fn test_bare_host_path_no_schema_with_subpath() {
        // example.com/api should match example.com/api/users too
        let rules = parse_rules("example.com/api host://localhost:3000").unwrap();
        assert_eq!(rules.len(), 1);
        if let Pattern::NoSchema { host, path } = &rules[0].pattern {
            assert_eq!(host, "example.com");
            assert_eq!(path.as_deref(), Some("/api"));
        } else {
            panic!("Expected NoSchema pattern, got {:?}", rules[0].pattern);
        }
        let pattern = &rules[0].pattern;
        assert!(pattern.matches("https://example.com/api/users"));
        assert!(pattern.matches("http://example.com/api"));
        assert!(!pattern.matches("https://example.com/other"));
    }
}
