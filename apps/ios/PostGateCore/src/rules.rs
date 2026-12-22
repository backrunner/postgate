use crate::{FilterType, PatternType, Rule, RuleFilter, RuleMatch};
use regex::Regex;

pub struct RuleEngine {
    rules: Vec<Rule>,
    compiled_patterns: Vec<(usize, CompiledPattern)>,
}

enum CompiledPattern {
    Exact(String),
    Wildcard(Vec<char>),
    Regex(Regex),
    PathPrefix(String),
    Domain(String),
    Url(String),
}

impl RuleEngine {
    pub fn new(rules: Vec<Rule>) -> Self {
        let mut compiled_patterns = Vec::new();

        for (idx, rule) in rules.iter().enumerate() {
            let pattern = match rule.pattern_type {
                PatternType::Exact => CompiledPattern::Exact(rule.pattern.clone()),
                PatternType::Wildcard => CompiledPattern::Wildcard(rule.pattern.chars().collect()),
                PatternType::Regex => {
                    if let Ok(re) = Regex::new(&rule.pattern) {
                        CompiledPattern::Regex(re)
                    } else {
                        continue;
                    }
                }
                PatternType::PathPrefix => CompiledPattern::PathPrefix(rule.pattern.clone()),
                PatternType::Domain => {
                    CompiledPattern::Domain(normalize_domain_pattern(&rule.pattern))
                }
                PatternType::Url => {
                    let Ok(url) = url::Url::parse(&rule.pattern) else {
                        continue;
                    };
                    CompiledPattern::Url(url.to_string())
                }
            };

            compiled_patterns.push((idx, pattern));
        }

        Self {
            rules,
            compiled_patterns,
        }
    }

    pub fn match_request(&self, url: &str, method: &str) -> Option<RuleMatch> {
        for (idx, pattern) in &self.compiled_patterns {
            let rule = &self.rules[*idx];

            if !rule.is_enabled {
                continue;
            }

            // Check filters first
            if !self.check_filters(&rule.filters, url, method) {
                continue;
            }

            // Check pattern
            if self.pattern_matches(pattern, url) {
                return Some(RuleMatch {
                    rule_id: rule.id.clone(),
                    action: rule.action.clone(),
                });
            }
        }

        None
    }

    fn check_filters(&self, filters: &[RuleFilter], url: &str, method: &str) -> bool {
        for filter in filters {
            match filter.filter_type {
                FilterType::Method => {
                    if !method.eq_ignore_ascii_case(&filter.value) {
                        return false;
                    }
                }
                FilterType::Protocol => {
                    let Ok(parsed) = url::Url::parse(url) else {
                        return false;
                    };
                    if !parsed.scheme().eq_ignore_ascii_case(&filter.value) {
                        return false;
                    }
                }
                FilterType::Port => {
                    let Ok(port) = filter.value.parse::<u16>() else {
                        return false;
                    };
                    if url::Url::parse(url)
                        .ok()
                        .and_then(|u| u.port_or_known_default())
                        != Some(port)
                    {
                        return false;
                    }
                }
                // Request matching has no response metadata. Never match unconditionally.
                FilterType::ContentType => return false,
            }
        }

        true
    }

    fn pattern_matches(&self, pattern: &CompiledPattern, url: &str) -> bool {
        match pattern {
            CompiledPattern::Exact(p) => url == p,
            CompiledPattern::Wildcard(p) => wildcard_matches(p, url),
            CompiledPattern::Regex(re) => re.is_match(url),
            CompiledPattern::PathPrefix(p) => url::Url::parse(url)
                .map(|parsed| parsed.path().starts_with(p))
                .unwrap_or_else(|_| url.starts_with(p)),
            CompiledPattern::Domain(p) => {
                if let Ok(parsed) = url::Url::parse(url) {
                    if let Some(domain) = parsed.host_str() {
                        domain == p || domain.ends_with(&format!(".{}", p))
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
            CompiledPattern::Url(p) => {
                if let Ok(parsed) = url::Url::parse(url) {
                    parsed.as_str() == p
                } else {
                    false
                }
            }
        }
    }
}

/// Matches the whole URL, where `*` is any text and `?` is one character. The scheme and host
/// ignore ASCII case, and a URL without a path also matches as if it ended its host with `/`.
fn wildcard_matches(pattern: &[char], url: &str) -> bool {
    let host_start = url.find("://").map_or(0, |i| i + 3);
    let host_end = url[host_start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |i| host_start + i);
    let (origin, rest) = url.split_at(host_end);
    let origin_len = origin.chars().count();
    if glob_matches(pattern, &url.chars().collect::<Vec<_>>(), origin_len) {
        return true;
    }
    !rest.starts_with('/')
        && glob_matches(
            pattern,
            &format!("{origin}/{rest}").chars().collect::<Vec<_>>(),
            origin_len,
        )
}

fn glob_matches(pattern: &[char], text: &[char], ignore_case_until: usize) -> bool {
    let (mut p, mut t) = (0, 0);
    // The latest `*` and the text position its match currently ends at.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        let same = pattern.get(p).is_some_and(|c| match c {
            '*' => false,
            '?' => true,
            c => *c == text[t] || (t < ignore_case_until && c.eq_ignore_ascii_case(&text[t])),
        });
        if same {
            p += 1;
            t += 1;
        } else if pattern.get(p) == Some(&'*') {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            star = Some((star_p, star_t + 1));
            p = star_p + 1;
            t = star_t + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

fn normalize_domain_pattern(pattern: &str) -> String {
    let trimmed = pattern.trim();
    match url::Host::parse(trimmed) {
        Ok(host) => host.to_string().to_ascii_lowercase(),
        Err(_) => trimmed.to_ascii_lowercase(),
    }
}

pub fn match_rule_impl(rules: &[Rule], url: &str, method: &str) -> Option<RuleMatch> {
    let engine = RuleEngine::new(rules.to_vec());
    engine.match_request(url, method)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuleAction;

    fn create_test_rule(pattern: &str, pattern_type: PatternType, action: RuleAction) -> Rule {
        Rule {
            id: "test".to_string(),
            pattern: pattern.to_string(),
            pattern_type,
            action,
            filters: vec![],
            is_enabled: true,
        }
    }

    #[test]
    fn test_exact_match() {
        let rule = create_test_rule(
            "https://example.com/api",
            PatternType::Exact,
            RuleAction::Host {
                value: "localhost".to_string(),
            },
        );

        let result = match_rule_impl(
            std::slice::from_ref(&rule),
            "https://example.com/api",
            "GET",
        );
        assert!(result.is_some());
    }

    #[test]
    fn test_wildcard_match() {
        let rule = create_test_rule(
            "*.example.com/api/*",
            PatternType::Wildcard,
            RuleAction::Host {
                value: "localhost".to_string(),
            },
        );

        let result = match_rule_impl(
            std::slice::from_ref(&rule),
            "api.example.com/api/users",
            "GET",
        );
        assert!(result.is_some());
    }

    #[test]
    fn test_domain_match() {
        let rule = create_test_rule(
            "example.com",
            PatternType::Domain,
            RuleAction::Host {
                value: "localhost".to_string(),
            },
        );

        let result = match_rule_impl(
            std::slice::from_ref(&rule),
            "https://api.example.com/test",
            "GET",
        );
        assert!(result.is_some());

        let result = match_rule_impl(
            std::slice::from_ref(&rule),
            "https://example.com/test",
            "GET",
        );
        assert!(result.is_some());

        let result = match_rule_impl(std::slice::from_ref(&rule), "https://other.com/test", "GET");
        assert!(result.is_none());
    }

    #[test]
    fn test_method_filter() {
        let rule = Rule {
            id: "test".to_string(),
            pattern: "*.example.com/*".to_string(),
            pattern_type: PatternType::Wildcard,
            action: RuleAction::Host {
                value: "localhost".to_string(),
            },
            filters: vec![RuleFilter {
                filter_type: FilterType::Method,
                value: "POST".to_string(),
            }],
            is_enabled: true,
        };

        let result = match_rule_impl(std::slice::from_ref(&rule), "api.example.com/test", "POST");
        assert!(result.is_some());

        let result = match_rule_impl(std::slice::from_ref(&rule), "api.example.com/test", "GET");
        assert!(result.is_none());
    }

    #[test]
    fn test_protocol_filter() {
        let rule = Rule {
            id: "test".to_string(),
            pattern: "*example.com/*".to_string(),
            pattern_type: PatternType::Wildcard,
            action: RuleAction::Host {
                value: "localhost".to_string(),
            },
            filters: vec![RuleFilter {
                filter_type: FilterType::Protocol,
                value: "https".to_string(),
            }],
            is_enabled: true,
        };

        let result = match_rule_impl(
            std::slice::from_ref(&rule),
            "https://example.com/test",
            "GET",
        );
        assert!(result.is_some());

        let result = match_rule_impl(
            std::slice::from_ref(&rule),
            "http://example.com/test",
            "GET",
        );
        assert!(result.is_none());
    }

    #[test]
    fn test_disabled_rule() {
        let rule = Rule {
            id: "test".to_string(),
            pattern: "*.example.com/*".to_string(),
            pattern_type: PatternType::Wildcard,
            action: RuleAction::Host {
                value: "localhost".to_string(),
            },
            filters: vec![],
            is_enabled: false,
        };

        let result = match_rule_impl(std::slice::from_ref(&rule), "api.example.com/test", "GET");
        assert!(result.is_none());
    }

    #[test]
    fn test_multiple_rules_priority() {
        let rule1 = create_test_rule(
            "*.example.com/*",
            PatternType::Wildcard,
            RuleAction::Host {
                value: "first".to_string(),
            },
        );

        let rule2 = create_test_rule(
            "api.example.com/*",
            PatternType::Wildcard,
            RuleAction::Host {
                value: "second".to_string(),
            },
        );

        // First rule should match first
        let result = match_rule_impl(&[rule1, rule2], "api.example.com/test", "GET");
        assert!(result.is_some());

        assert!(matches!(result.unwrap().action, RuleAction::Host {value} if value == "first"));
    }

    #[test]
    fn swift_rule_and_literal_wildcard() {
        let rules: Vec<Rule> = serde_json::from_str(r#"[{"patternType":"wildcard","pattern":"https://a.test/a+b/*","id":"1","action":{"type":"statusCode","value":404},"isEnabled":true,"filters":[{"type":"method","value":"GET"}]}]"#).unwrap();
        assert!(match_rule_impl(&rules, "https://a.test/ab/q", "GET").is_none());
        let hit = match_rule_impl(&rules, "https://a.test/a+b/q", "GET").unwrap();
        assert_eq!(
            serde_json::to_value(hit.action).unwrap(),
            serde_json::json!({"type":"statusCode","value":404})
        );
    }

    #[test]
    fn wildcard_bare_host_and_host_case() {
        let matches = |pattern: &str, url: &str| {
            let rule = create_test_rule(pattern, PatternType::Wildcard, RuleAction::Cors);
            match_rule_impl(&[rule], url, "GET").is_some()
        };
        assert!(matches("https://example.com/*", "https://example.com"));
        assert!(matches("https://example.com/", "https://example.com"));
        assert!(matches("https://example.com/*", "https://example.com?q=1"));
        assert!(matches("https://example.com", "https://example.com"));
        assert!(!matches("https://example.com", "https://example.com/"));
        assert!(!matches(
            "https://example.com/*",
            "https://example.com.evil.test"
        ));

        assert!(matches("https://example.com/*", "https://Example.COM/a"));
        assert!(matches("*.Example.com/*", "https://api.example.com/a"));
        assert!(!matches(
            "https://example.com/API/*",
            "https://example.com/api/a"
        ));

        assert!(matches("*", "https://example.com/a/b?c=d"));
        assert!(matches("*/v?/*/end*", "https://a.test/v1/x/end/v2/y/end"));
        assert!(!matches("*/v?/end", "https://a.test/v10/end"));
        assert!(matches(
            "https://a.test/a(b)[c]*",
            "https://a.test/a(b)[c]d"
        ));
        assert!(matches("https://a.test/*?q=*", "https://a.test/日本?q=é"));
        assert!(!matches("", "https://a.test/"));
    }

    #[test]
    fn normalized_urls_and_paths() {
        let mut rule = create_test_rule(
            "https://EXAMPLE.test:443",
            PatternType::Url,
            RuleAction::Cors,
        );
        assert!(
            match_rule_impl(std::slice::from_ref(&rule), "https://example.test/", "GET").is_some()
        );
        rule.pattern_type = PatternType::PathPrefix;
        rule.pattern = "/api".into();
        assert!(match_rule_impl(
            std::slice::from_ref(&rule),
            "https://example.test/api/a",
            "GET"
        )
        .is_some());
        assert!(match_rule_impl(&[rule], "https://example.test/?q=/api/a", "GET").is_none());
    }

    #[test]
    fn idn_domain_matching() {
        let rule = create_test_rule("münchen.de", PatternType::Domain, RuleAction::Cors);
        assert!(match_rule_impl(
            std::slice::from_ref(&rule),
            "https://münchen.de/stadt",
            "GET"
        )
        .is_some());
        assert!(match_rule_impl(
            std::slice::from_ref(&rule),
            "https://api.MÜNCHEN.de/v1",
            "GET"
        )
        .is_some());
        assert!(match_rule_impl(
            std::slice::from_ref(&rule),
            "https://xn--mnchen-3ya.de/v1",
            "GET"
        )
        .is_some());
        assert!(
            match_rule_impl(std::slice::from_ref(&rule), "https://berlin.de/v1", "GET").is_none()
        );
    }
}
