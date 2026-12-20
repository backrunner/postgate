use super::{
    MatchedRuleExplain, PostGateApi, RuleExplainInput, RuleExplainResult, RuleParseIssue,
    RuleParseResult,
};
use crate::commands::rules::{WhistleImportInput, WhistleImportResult};
use crate::error::{PostGateError, Result};
use crate::rules::{
    apply_request_rules_with_values, apply_response_rules_with_values, capture_enabled,
    parse_rules_with_external_includes, parse_rules_with_inline, rules_require_request_body,
    rules_require_response_body_for_response, should_abort, should_passthrough_tls, ResolveCtx,
    Rule, RuleAction, RuleEngine, RuleGroup,
};
use crate::values::RequestCtx;
use std::collections::HashMap;
use url::Url;
use uuid::Uuid;

impl PostGateApi {
    pub async fn list_rule_groups(&self) -> Result<Vec<RuleGroup>> {
        let groups = self.state.rule_engine.get_all_groups();
        if !groups.is_empty() {
            return Ok(groups);
        }

        let db = self.state.get_database().await?;
        let db_groups = db.get_rule_groups().await?;
        for group in &db_groups {
            self.state.rule_engine.upsert_group(group.clone());
        }
        Ok(db_groups)
    }

    pub async fn get_rule_group(&self, id: &str) -> Result<Option<RuleGroup>> {
        if let Some(group) = self.state.rule_engine.get_group(id) {
            return Ok(Some(group));
        }
        Ok(self
            .list_rule_groups()
            .await?
            .into_iter()
            .find(|group| group.id == id))
    }

    pub async fn get_rule_group_by_name(&self, name: &str) -> Result<Option<RuleGroup>> {
        Ok(self
            .list_rule_groups()
            .await?
            .into_iter()
            .find(|group| group.name.eq_ignore_ascii_case(name)))
    }

    pub fn validate_rules(&self, content: &str) -> RuleParseResult {
        // Do NOT expand filesystem `@file` / `includeFile://` includes during
        // read-only validation: `postgate.rules.validate` only requires
        // `rules:read` scope and must never read arbitrary host files.
        match parse_rules_with_inline(content) {
            Ok((rules, _inline_values)) => {
                let warnings = collect_parse_warnings(content, &rules);
                RuleParseResult {
                    success: true,
                    rules,
                    errors: vec![],
                    warnings,
                }
            }
            Err(e) => RuleParseResult {
                success: false,
                rules: vec![],
                errors: vec![RuleParseIssue {
                    line: 1,
                    message: e.to_string(),
                    content: String::new(),
                }],
                warnings: vec![],
            },
        }
    }

    pub async fn save_rule_group(&self, mut group: RuleGroup) -> Result<RuleGroup> {
        // Ensure existing SQLite groups are hydrated first so saving a group
        // before `list_rule_groups` has run does not leave `rule_engine`
        // populated with only this single group.
        let _ = self.list_rule_groups().await?;
        let now = chrono::Utc::now().timestamp_millis();
        let (rules, inline_values) = parse_rules_with_external_includes(&group.raw_content, None)?;
        if group.id.is_empty() {
            group.id = Uuid::new_v4().to_string();
        }
        if group.created_at == 0 {
            group.created_at = now;
        }
        group.updated_at = now;
        group.rules = rules;
        group.inline_values = inline_values;

        self.state.rule_engine.upsert_group(group.clone());
        let db = self.state.get_database().await?;
        db.save_rule_group(&group).await?;
        crate::rule_events::notify_rule_groups_changed(&self.state).await;
        Ok(group)
    }

    pub async fn append_rule_lines(&self, id: &str, lines: &[String]) -> Result<RuleGroup> {
        let mut group = self
            .get_rule_group(id)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("Rule group '{}' not found", id)))?;
        if !group.raw_content.is_empty() && !group.raw_content.ends_with('\n') {
            group.raw_content.push('\n');
        }
        group.raw_content.push_str(&lines.join("\n"));
        group.raw_content.push('\n');
        self.save_rule_group(group).await
    }

    pub async fn remove_rule_lines(&self, id: &str, lines_to_remove: &[String]) -> Result<RuleGroup> {
        let mut group = self
            .get_rule_group(id)
            .await?
            .ok_or_else(|| PostGateError::NotFound(format!("Rule group '{}' not found", id)))?;
        let needles: Vec<&str> = lines_to_remove.iter().map(|s| s.trim()).collect();
        let kept: Vec<&str> = group
            .raw_content
            .lines()
            .filter(|line| !needles.contains(&line.trim()))
            .collect();
        group.raw_content = kept.join("\n");
        if !group.raw_content.is_empty() {
            group.raw_content.push('\n');
        }
        self.save_rule_group(group).await
    }

    pub async fn toggle_rule_group(&self, id: &str, enabled: bool) -> Result<bool> {
        // Ensure rules are loaded before toggling
        let _ = self.list_rule_groups().await?;
        let toggled = self.state.rule_engine.toggle_group(id, enabled);
        if toggled {
            if let Some(group) = self.state.rule_engine.get_group(id) {
                let db = self.state.get_database().await?;
                db.save_rule_group(&group).await?;
            }
            crate::rule_events::notify_rule_groups_changed(&self.state).await;
        }
        Ok(toggled)
    }

    pub async fn delete_rule_group(&self, id: &str) -> Result<bool> {
        let removed = self.state.rule_engine.remove_group(id);
        let db = self.state.get_database().await?;
        let deleted = db.delete_rule_group(id).await?;
        if deleted || removed.is_some() {
            crate::rule_events::notify_rule_groups_changed(&self.state).await;
        }
        Ok(deleted || removed.is_some())
    }

    pub fn has_active_debug_rules(&self) -> bool {
        self.state.rule_engine.has_active_debug_rules()
    }

    pub async fn import_whistle_rules(
        &self,
        input: WhistleImportInput,
    ) -> Result<WhistleImportResult> {
        crate::commands::rules::import_whistle_rules_core(&self.state, input).await
    }

    /// Dry-run & explain how active (or candidate) Whistle rules match and
    /// transform a sample request/response without sending network traffic.
    pub async fn explain_rules(&self, input: RuleExplainInput) -> Result<RuleExplainResult> {
        let parsed = Url::parse(&input.url)
            .map_err(|e| PostGateError::InvalidState(format!("Invalid URL '{}': {}", input.url, e)))?;
        let protocol = parsed.scheme().to_string();
        let host = parsed
            .host_str()
            .ok_or_else(|| PostGateError::InvalidState("URL missing host".into()))?
            .to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(if protocol == "https" || protocol == "wss" { 443 } else { 80 });
        let mut path = parsed.path().to_string();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(q) = parsed.query() {
            path.push('?');
            path.push_str(q);
        }

        let method = if input.method.trim().is_empty() {
            "GET".to_string()
        } else {
            input.method.to_ascii_uppercase()
        };

        let lower_req_headers: HashMap<String, String> = input
            .headers
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect();
        let lower_res_headers: HashMap<String, String> = input
            .response_headers
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect();

        let _ = self.state.ensure_values_loaded().await;

        let temp_engine: Option<RuleEngine> = if let Some(ref candidate) = input.candidate_rules {
            // Avoid host filesystem `@file` reads on read-only `rules:read` explain calls.
            let (rules, inline_values) = parse_rules_with_inline(candidate)?;
            let engine = RuleEngine::new();
            engine.upsert_group(RuleGroup {
                id: "candidate".into(),
                name: "candidate".into(),
                folder: None,
                enabled: true,
                priority: 0,
                rules,
                raw_content: candidate.clone(),
                created_at: 0,
                updated_at: 0,
                inline_values,
            });
            Some(engine)
        } else {
            let _ = self.list_rule_groups().await?;
            None
        };

        let engine_ref = temp_engine.as_ref().unwrap_or(&self.state.rule_engine);
        let matched = engine_ref.match_request_with_client_ip(
            &method,
            &host,
            &path,
            &protocol,
            port,
            &lower_req_headers,
            input.client_ip.as_deref(),
        );

        let query_map: HashMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let empty_cookies = HashMap::new();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let req_ctx = RequestCtx {
            url: &input.url,
            method: &method,
            client_ip: input.client_ip.as_deref().unwrap_or("127.0.0.1"),
            req_headers: &lower_req_headers,
            query: &query_map,
            req_cookies: &empty_cookies,
            now_ms,
        };
        let resolve_ctx = ResolveCtx {
            store: Some(&self.state.values_store),
            ctx: Some(&req_ctx),
            remote_resources: None,
        };

        let req_mod = apply_request_rules_with_values(
            &matched,
            &input.url,
            &method,
            &lower_req_headers,
            None,
            &resolve_ctx,
        );
        let res_status = input.response_status.unwrap_or(200);
        let res_ct = lower_res_headers.get("content-type").cloned();
        let res_mod = apply_response_rules_with_values(
            &matched,
            &input.url,
            &method,
            &lower_req_headers,
            &lower_res_headers,
            res_status,
            None,
            res_ct.as_deref(),
            &resolve_ctx,
        );

        let req_headers_changed: HashMap<String, String> = req_mod
            .headers
            .iter()
            .filter(|(k, v)| lower_req_headers.get(*k) != Some(*v))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let res_headers_changed: HashMap<String, String> = res_mod
            .headers
            .iter()
            .filter(|(k, v)| lower_res_headers.get(*k) != Some(*v))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        let matched_explain: Vec<MatchedRuleExplain> = matched
            .iter()
            .map(|m| MatchedRuleExplain {
                raw_line: m.rule.raw_line.clone(),
                remaining_path: m.remaining_path.clone(),
                negated: m.rule.negated,
                priority: m.rule.priority,
            })
            .collect();

        Ok(RuleExplainResult {
            url: input.url.clone(),
            method: method.clone(),
            matched_count: matched_explain.len(),
            matched_rules: matched_explain,
            target_host: req_mod.target_host.clone(),
            modified_path: req_mod.path.clone(),
            short_circuit_status: req_mod.short_circuit.as_ref().map(|s| s.status),
            passthrough_tls: should_passthrough_tls(&req_mod),
            abort: should_abort(&req_mod),
            capture_enabled: capture_enabled(&req_mod),
            delay_ms: req_mod.delay_ms,
            response_delay_ms: res_mod.delay_ms,
            response_status_override: res_mod.status_code,
            inject_debug: res_mod.inject_debug,
            requires_request_body: rules_require_request_body(&matched),
            requires_response_body: rules_require_response_body_for_response(
                &matched,
                &input.url,
                &method,
                &lower_req_headers,
                &lower_res_headers,
                res_status,
                res_ct.as_deref(),
            ),
            plugin: req_mod.plugin.as_ref().map(|p| p.name.clone()),
            request_headers_added_or_changed: req_headers_changed,
            request_headers_removed: req_mod.headers_to_remove,
            response_headers_added_or_changed: res_headers_changed,
            response_headers_removed: res_mod.headers_to_remove,
        })
    }
}

fn collect_parse_warnings(content: &str, rules: &[Rule]) -> Vec<RuleParseIssue> {
    rules
        .iter()
        .flat_map(|rule| {
            rule.actions.iter().filter_map(move |action| {
                if let RuleAction::Unsupported { protocol, value } = action {
                    let needle = rule.raw_line.trim();
                    let line = content
                        .lines()
                        .position(|l| l.trim() == needle)
                        .map(|idx| idx + 1)
                        .unwrap_or(0);
                    Some(RuleParseIssue {
                        line,
                        message: format!("Unsupported Whistle protocol: {}://{}", protocol, value),
                        content: rule.raw_line.clone(),
                    })
                } else {
                    None
                }
            })
        })
        .collect()
}
