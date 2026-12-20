use crate::{FilterType, PatternType, Rule, RuleFilter, RuleMatch};
use regex::Regex;

pub struct RuleEngine {
    rules: Vec<Rule>,
    compiled_patterns: Vec<(usize, CompiledPattern)>,
}

enum CompiledPattern {
    Exact(String),
    Wildcard(Regex),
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
                PatternType::Wildcard => {
                    let regex_pattern = regex::escape(&rule.pattern)
                        .replace(r"\*", ".*")
                        .replace(r"\?", ".");

                    if let Ok(re) = Regex::new(&format!("^{}$", regex_pattern)) {
                        CompiledPattern::Wildcard(re)
                    } else {
                        continue;
                    }
                }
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
            CompiledPattern::Wildcard(re) | CompiledPattern::Regex(re) => re.is_match(url),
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
