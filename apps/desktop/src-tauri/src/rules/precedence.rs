//! Which of several matching rules wins.
//!
//! Matched rules arrive in the order the user wrote them. Like Whistle, the
//! first rule wins whenever two of them set the same thing, so a specific rule
//! placed above a broad one takes effect. Rules that can be combined (headers,
//! query parameters, injected scripts, …) all apply.

use super::engine::MatchedRule;
use super::types::RuleAction;
use std::mem::discriminant;

/// Things only one rule can decide.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// Where the response comes from: URL mapping, file, mock, redirect, status.
    Source,
    /// `host://ip:port`, which can be combined with none of the above but
    /// doesn't compete with a file or mock either.
    Host,
    Proxy,
    ResponseBody,
    /// Any other action, exclusive among its own kind.
    Kind(std::mem::Discriminant<RuleAction>),
}

enum Precedence {
    /// Only the first rule counts.
    First(Slot),
    /// All rules count, applied last to first so that the first one has the
    /// final say (and prepended content ends up in source order).
    Reverse,
    /// All rules count, in source order.
    InOrder,
}

/// Whether a `host://` target replaces scheme, host and base path
/// (`http://127.0.0.1:3000/app`) instead of only choosing the server.
pub(crate) fn is_url_mapping(target: &str) -> bool {
    target.contains("://") || target.contains('/')
}

fn precedence(action: &RuleAction) -> Precedence {
    use Precedence::{First, InOrder, Reverse};
    match action {
        RuleAction::Host { target } if !is_url_mapping(target) => First(Slot::Host),
        RuleAction::Host { .. }
        | RuleAction::File { .. }
        | RuleAction::Mock { .. }
        | RuleAction::Redirect { .. }
        | RuleAction::StatusCode { .. } => First(Slot::Source),
        RuleAction::HttpProxy { .. }
        | RuleAction::HttpsProxy { .. }
        | RuleAction::SocksProxy { .. } => First(Slot::Proxy),
        RuleAction::ResponseBody { .. } | RuleAction::JsonBody { .. } | RuleAction::Echo => {
            First(Slot::ResponseBody)
        }
        RuleAction::Method { .. }
        | RuleAction::UserAgent { .. }
        | RuleAction::Referer { .. }
        | RuleAction::Auth { .. }
        | RuleAction::ForwardedFor { .. }
        | RuleAction::RequestType { .. }
        | RuleAction::RequestCharset { .. }
        | RuleAction::RequestBody { .. }
        | RuleAction::HtmlBody { .. }
        | RuleAction::JsBody { .. }
        | RuleAction::CssBody { .. }
        | RuleAction::ResponseType { .. }
        | RuleAction::ResponseCharset { .. }
        | RuleAction::Attachment { .. }
        | RuleAction::Cache { .. }
        | RuleAction::ReplaceStatus { .. }
        | RuleAction::ResponseFor { .. }
        | RuleAction::Debug { .. }
        | RuleAction::Plugin { .. }
        | RuleAction::Timeout { .. } => First(Slot::Kind(discriminant(action))),
        RuleAction::RequestHeaders { .. }
        | RuleAction::ResponseHeaders { .. }
        | RuleAction::UrlParams { .. }
        | RuleAction::RequestMerge { .. }
        | RuleAction::ResponseMerge { .. }
        | RuleAction::RequestCookies { .. }
        | RuleAction::ResponseCookies { .. }
        | RuleAction::RequestCors { .. }
        | RuleAction::ResponseCors { .. }
        // Delay and speed cover both directions in one action, so a later rule
        // may still fill in the direction an earlier one left out.
        | RuleAction::Delay { .. }
        | RuleAction::Speed { .. }
        | RuleAction::RequestPrepend { .. }
        | RuleAction::ResponsePrepend { .. }
        | RuleAction::HtmlPrepend { .. }
        | RuleAction::JsPrepend { .. }
        | RuleAction::CssPrepend { .. } => Reverse,
        _ => InOrder,
    }
}

/// Position of an action in the pipeline. Rules are written in any order, but
/// for example `resAppend://` has to run after `resBody://`, and everything
/// that depends on the content type after `resType://`.
fn phase(action: &RuleAction) -> u8 {
    match action {
        RuleAction::ResponseBody { .. }
        | RuleAction::JsonBody { .. }
        | RuleAction::Echo
        | RuleAction::Mock { .. } => 1,
        RuleAction::RequestHeaders { .. } | RuleAction::ResponseHeaders { .. } => 2,
        RuleAction::RequestType { .. } | RuleAction::ResponseType { .. } => 3,
        RuleAction::RequestCharset { .. }
        | RuleAction::ResponseCharset { .. }
        | RuleAction::RequestCookies { .. }
        | RuleAction::RequestCors { .. }
        | RuleAction::ResponseCors { .. }
        | RuleAction::UserAgent { .. }
        | RuleAction::Referer { .. }
        | RuleAction::Auth { .. }
        | RuleAction::ForwardedFor { .. }
        | RuleAction::Attachment { .. }
        | RuleAction::Cache { .. }
        | RuleAction::ReplaceStatus { .. }
        | RuleAction::ResponseFor { .. } => 4,
        RuleAction::RequestBody { .. }
        | RuleAction::HtmlBody { .. }
        | RuleAction::JsBody { .. }
        | RuleAction::CssBody { .. } => 5,
        RuleAction::RequestMerge { .. } | RuleAction::ResponseMerge { .. } => 6,
        RuleAction::UrlParams { .. } => 7,
        RuleAction::PathReplace { .. }
        | RuleAction::RequestReplace { .. }
        | RuleAction::ResponseReplace { .. }
        | RuleAction::HtmlReplace { .. }
        | RuleAction::JsReplace { .. }
        | RuleAction::CssReplace { .. } => 8,
        RuleAction::RequestPrepend { .. }
        | RuleAction::RequestAppend { .. }
        | RuleAction::ResponsePrepend { .. }
        | RuleAction::ResponseAppend { .. }
        | RuleAction::HtmlPrepend { .. }
        | RuleAction::HtmlAppend { .. }
        | RuleAction::JsPrepend { .. }
        | RuleAction::JsAppend { .. }
        | RuleAction::CssPrepend { .. }
        | RuleAction::CssAppend { .. } => 9,
        RuleAction::Debug { .. } | RuleAction::DeleteHeaders { .. } => 10,
        _ => 0,
    }
}

/// The actions to execute, in execution order, for the rules that pass
/// `applies`.
pub(super) fn effective_actions(
    matched_rules: &[MatchedRule],
    applies: impl Fn(&MatchedRule) -> bool,
) -> Vec<(&MatchedRule, &RuleAction)> {
    let mut taken: Vec<Slot> = Vec::new();
    let mut in_order = Vec::new();
    let mut reversed = Vec::new();
    for matched in matched_rules {
        if !matched.rule.enabled || !applies(matched) {
            continue;
        }
        for action in &matched.rule.actions {
            match precedence(action) {
                Precedence::First(slot) => {
                    if !taken.contains(&slot) {
                        taken.push(slot);
                        in_order.push((matched, action));
                    }
                }
                Precedence::Reverse => reversed.push((matched, action)),
                Precedence::InOrder => in_order.push((matched, action)),
            }
        }
    }
    in_order.extend(reversed.into_iter().rev());
    in_order.sort_by_key(|(_, action)| phase(action));
    in_order
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{
        apply_request_rules, apply_response_rules, parse_rules_with_inline, RuleEngine, RuleGroup,
    };
    use bytes::Bytes;
    use std::collections::HashMap;

    fn matches(rules: &str, url: &str) -> Vec<MatchedRule> {
        let (parsed, inline_values) = parse_rules_with_inline(rules).unwrap();
        let engine = RuleEngine::new();
        engine.upsert_group(RuleGroup {
            id: "g".into(),
            name: "g".into(),
            folder: None,
            enabled: true,
            priority: 0,
            rules: parsed,
            raw_content: rules.into(),
            created_at: 0,
            updated_at: 0,
            inline_values,
        });
        let parsed = url::Url::parse(url).unwrap();
        let path = &parsed[url::Position::BeforePath..];
        engine.match_request(
            "GET",
            parsed.host_str().unwrap(),
            path,
            parsed.scheme(),
            parsed.port_or_known_default().unwrap(),
            &HashMap::new(),
        )
    }

    #[test]
    fn first_rule_wins_for_exclusive_actions() {
        let url = "http://a.com/api/x";
        let matched = matches(
            "a.com/api statusCode://201\na.com file:///nope\na.com ua://first\na.com ua://second",
            url,
        );
        let request = apply_request_rules(&matched, url, "GET", &HashMap::new(), None);
        assert_eq!(request.short_circuit.unwrap().status, 201);
        assert_eq!(request.headers["user-agent"], "first");
    }

    #[test]
    fn combined_actions_merge_and_the_first_rule_has_the_final_say() {
        let url = "http://a.com/";
        let matched = matches(
            "a.com resHeaders://x=1&y=1\na.com resHeaders://x=2&z=2\na.com reqDelay://10\na.com reqDelay://20 resDelay://30",
            url,
        );
        let response = apply_response_rules(
            &matched,
            url,
            "GET",
            &HashMap::new(),
            &HashMap::new(),
            200,
            None,
            None,
        );
        assert_eq!(response.headers["x"], "1");
        assert_eq!(response.headers["y"], "1");
        assert_eq!(response.headers["z"], "2");
        assert_eq!(response.delay_ms, Some(30));
        let request = apply_request_rules(&matched, url, "GET", &HashMap::new(), None);
        assert_eq!(request.delay_ms, Some(10));
    }

    #[test]
    fn body_actions_run_in_pipeline_order() {
        let url = "http://a.com/";
        let matched = matches(
            "a.com resPrepend://1 resPrepend://2 resAppend://8 resAppend://9 resReplace://a=b\na.com resBody://a-a",
            url,
        );
        let response = apply_response_rules(
            &matched,
            url,
            "GET",
            &HashMap::new(),
            &HashMap::new(),
            200,
            Some(&Bytes::from_static(b"upstream")),
            Some("text/plain"),
        );
        assert_eq!(response.body.unwrap(), Bytes::from_static(b"12b-b89"));
    }
}
