use crate::api::PostGateApi;
use crate::error::{PostGateError, Result};
use crate::rules::{
    collect_external_include_files, is_external_include, parse_rules_report,
    parse_rules_with_external_includes, parse_rules_with_external_includes_and_deps, Rule,
    RuleGroup, RuleIssue,
};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tauri::State;
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

const EXTERNAL_RULE_WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// Result of parsing rules
#[derive(Debug, Clone, Serialize)]
pub struct ParseResult {
    pub success: bool,
    pub rules: Vec<Rule>,
    pub errors: Vec<ParseError>,
    pub warnings: Vec<ParseError>,
}

/// A parse error with location info
#[derive(Debug, Clone, Serialize)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
    pub content: String,
}

/// Input for importing a Whistle-exported rules file.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhistleImportInput {
    pub path: String,
    #[serde(default)]
    pub group_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhistleImportResult {
    pub groups: Vec<RuleGroup>,
    pub rule_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WhistleGroupDraft {
    name: String,
    folder: Option<String>,
    enabled: bool,
    raw_content: String,
}

/// Get all rule groups
#[tauri::command]
pub async fn get_rule_groups(state: State<'_, Arc<AppState>>) -> Result<Vec<RuleGroup>> {
    PostGateApi::new(Arc::clone(&state)).list_rule_groups().await
}

/// Save a rule group
#[tauri::command]
pub async fn save_rule_group(
    group: RuleGroup,
    state: State<'_, Arc<AppState>>,
) -> Result<RuleGroup> {
    PostGateApi::new(Arc::clone(&state))
        .save_rule_group(group)
        .await
}

/// Import a Whistle-exported rules file while preserving file names, folders,
/// order, enabled state, and raw rule content.
#[tauri::command]
pub async fn import_whistle_rules(
    input: WhistleImportInput,
    state: State<'_, Arc<AppState>>,
) -> Result<WhistleImportResult> {
    import_whistle_rules_core(state.inner(), input).await
}

pub(crate) async fn import_whistle_rules_core(
    state: &Arc<AppState>,
    input: WhistleImportInput,
) -> Result<WhistleImportResult> {
    let path = Path::new(&input.path);
    let content = tokio::fs::read_to_string(path).await?;
    let raw_content = strip_utf8_bom(&content).to_string();

    if raw_content.trim().is_empty() {
        return Err(PostGateError::InvalidState(
            "Whistle rules file is empty".into(),
        ));
    }

    let fallback_name = input
        .group_name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| derive_whistle_group_name(path));
    let drafts = parse_whistle_import_document(&raw_content, fallback_name)?;

    let db = state.get_database().await?;
    let existing_groups = db.get_rule_groups().await?;
    if state.rule_engine.get_all_groups().is_empty() {
        for group in &existing_groups {
            state.rule_engine.upsert_group(group.clone());
        }
    }
    let next_priority = existing_groups
        .iter()
        .map(|group| group.priority)
        .max()
        .unwrap_or(-1)
        .saturating_add(1);
    let now = chrono::Utc::now().timestamp_millis();
    let groups = drafts
        .into_iter()
        .enumerate()
        .map(|(index, draft)| {
            prepare_rule_group(
                RuleGroup {
                    id: Uuid::new_v4().to_string(),
                    name: draft.name,
                    folder: draft.folder,
                    enabled: draft.enabled,
                    priority: next_priority.saturating_add(index as i32),
                    rules: Vec::new(),
                    raw_content: draft.raw_content,
                    created_at: now,
                    updated_at: now,
                    inline_values: Default::default(),
                },
                now,
            )
        })
        .collect::<Result<Vec<_>>>()?;

    for group in &groups {
        db.save_rule_group(group).await?;
        state.rule_engine.upsert_group(group.clone());
    }
    crate::rule_events::notify_rule_groups_changed(state).await;

    Ok(WhistleImportResult {
        rule_count: groups.iter().map(|group| group.rules.len()).sum(),
        groups,
    })
}

async fn persist_rule_group(group: RuleGroup, state: &Arc<AppState>) -> Result<RuleGroup> {
    let now = chrono::Utc::now().timestamp_millis();
    let group = prepare_rule_group(group, now)?;

    // Update in-memory engine
    state.rule_engine.upsert_group(group.clone());

    // Persist to database
    let db = state.get_database().await?;
    db.save_rule_group(&group).await?;

    crate::rule_events::notify_rule_groups_changed(state).await;

    Ok(group)
}

fn prepare_rule_group(group: RuleGroup, now: i64) -> Result<RuleGroup> {
    // Parse rules + inline values from raw content.
    let (rules, inline_values) = parse_rules_with_external_includes(&group.raw_content, None)?;

    Ok(RuleGroup {
        id: if group.id.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            group.id
        },
        name: group.name,
        folder: group.folder,
        enabled: group.enabled,
        priority: group.priority,
        rules,
        raw_content: group.raw_content,
        created_at: if group.created_at == 0 {
            now
        } else {
            group.created_at
        },
        updated_at: now,
        inline_values,
    })
}

fn strip_utf8_bom(content: &str) -> &str {
    content.strip_prefix('\u{feff}').unwrap_or(content)
}

fn derive_whistle_group_name(path: &Path) -> String {
    path.file_stem()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|stem| format!("Whistle: {}", stem))
        .unwrap_or_else(|| "Whistle Import".to_string())
}

fn parse_whistle_import_document(
    raw_content: &str,
    fallback_name: String,
) -> Result<Vec<WhistleGroupDraft>> {
    let trimmed = raw_content.trim();
    let parsed = match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => value,
        Err(_) => {
            return Ok(vec![WhistleGroupDraft {
                name: fallback_name,
                folder: None,
                enabled: true,
                raw_content: raw_content.to_string(),
            }]);
        }
    };

    match parsed {
        Value::Object(entries) => {
            let groups = parse_whistle_export_object(&entries);
            if groups.is_empty() {
                Err(PostGateError::InvalidState(
                    "Whistle export does not contain any rule files".into(),
                ))
            } else {
                Ok(groups)
            }
        }
        Value::Array(lines) => Ok(vec![WhistleGroupDraft {
            name: fallback_name,
            folder: None,
            enabled: true,
            raw_content: join_whistle_rule_lines(&lines),
        }]),
        Value::String(content) => Ok(vec![WhistleGroupDraft {
            name: fallback_name,
            folder: None,
            enabled: true,
            raw_content: content,
        }]),
        _ => Err(PostGateError::InvalidState(
            "Unsupported Whistle rules export format".into(),
        )),
    }
}

fn parse_whistle_export_object(entries: &Map<String, Value>) -> Vec<WhistleGroupDraft> {
    let mut current_folder = None;
    let mut groups = Vec::new();

    for name in whistle_export_order(entries) {
        if let Some(folder) = name.strip_prefix('\r') {
            current_folder = Some(folder.trim().to_string()).filter(|folder| !folder.is_empty());
            continue;
        }

        let Some(value) = entries.get(&name) else {
            continue;
        };
        let Some((raw_content, enabled)) = whistle_rule_value(value) else {
            continue;
        };
        groups.push(WhistleGroupDraft {
            folder: if name == "Default" {
                None
            } else {
                current_folder.clone()
            },
            name,
            enabled: enabled.unwrap_or(true),
            raw_content,
        });
    }

    groups
}

fn whistle_export_order(entries: &Map<String, Value>) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();

    let ordered = entries.get("").and_then(|value| match value {
        Value::Array(list) => Some(list),
        Value::Object(value) => value.get("list").and_then(Value::as_array),
        _ => None,
    });
    if let Some(ordered) = ordered {
        for name in ordered.iter().filter_map(Value::as_str) {
            if entries.contains_key(name) && seen.insert(name.to_string()) {
                names.push(name.to_string());
            }
        }
    }

    for name in entries.keys().filter(|name| !name.is_empty()) {
        if seen.insert(name.clone()) {
            names.push(name.clone());
        }
    }
    names
}

fn whistle_rule_value(value: &Value) -> Option<(String, Option<bool>)> {
    match value {
        Value::String(content) => Some((content.clone(), None)),
        Value::Array(lines) => Some((join_whistle_rule_lines(lines), None)),
        Value::Object(item) => item.get("rules").and_then(|rules| match rules {
            Value::String(content) => {
                Some((content.clone(), item.get("enable").and_then(Value::as_bool)))
            }
            Value::Array(lines) => Some((
                join_whistle_rule_lines(lines),
                item.get("enable").and_then(Value::as_bool),
            )),
            _ => None,
        }),
        _ => None,
    }
}

fn join_whistle_rule_lines(lines: &[Value]) -> String {
    lines
        .iter()
        .map(|line| match line {
            Value::Null => String::new(),
            Value::String(line) => line.clone(),
            value => value.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Delete a rule group
#[tauri::command]
pub async fn delete_rule_group(id: String, state: State<'_, Arc<AppState>>) -> Result<bool> {
    PostGateApi::new(Arc::clone(&state))
        .delete_rule_group(&id)
        .await
}

/// Toggle a rule group's enabled state
#[tauri::command]
pub async fn toggle_rule_group(
    id: String,
    enabled: bool,
    state: State<'_, Arc<AppState>>,
) -> Result<bool> {
    PostGateApi::new(Arc::clone(&state))
        .toggle_rule_group(&id, enabled)
        .await
}

/// Parse rules from text (returns success/errors for validation)
#[tauri::command]
pub async fn parse_rules(content: String) -> Result<ParseResult> {
    Ok(parse_rules_for_editor(&content))
}

fn parse_rules_for_editor(content: &str) -> ParseResult {
    let own = parse_rules_report(content);
    let issue = |issue: RuleIssue| ParseError {
        line: issue.line,
        message: issue.message,
        content: issue.content,
    };

    match parse_rules_with_external_includes_and_deps(content, None) {
        Ok(parsed) => {
            // Problems inside an included file are shown on the line that
            // includes it.
            let include_line = content
                .lines()
                .position(is_external_include)
                .map_or(1, |index| index + 1);
            let merge = |own: Vec<RuleIssue>, all: Vec<RuleIssue>| -> Vec<ParseError> {
                let included: Vec<ParseError> = all
                    .into_iter()
                    .filter(|candidate| {
                        !own.iter().any(|known| {
                            known.content == candidate.content
                                && known.message == candidate.message
                        })
                    })
                    .map(|issue| ParseError {
                        line: include_line,
                        message: format!("In an included file: {}", issue.message),
                        content: issue.content,
                    })
                    .collect();
                own.into_iter().map(issue).chain(included).collect()
            };
            let errors = merge(own.errors, parsed.errors);
            ParseResult {
                success: errors.is_empty(),
                rules: parsed.rules,
                warnings: merge(own.warnings, parsed.warnings),
                errors,
            }
        }
        Err(e) => {
            let mut errors: Vec<ParseError> = own.errors.into_iter().map(issue).collect();
            errors.push(ParseError {
                line: content
                    .lines()
                    .position(is_external_include)
                    .map_or(1, |index| index + 1),
                message: e.to_string(),
                content: String::new(),
            });
            ParseResult {
                success: false,
                rules: own.rules,
                errors,
                warnings: own.warnings.into_iter().map(issue).collect(),
            }
        }
    }
}

pub fn start_external_rule_file_watcher(state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        let mut known_files: HashMap<std::path::PathBuf, Option<SystemTime>> = HashMap::new();
        let mut initialized = false;
        let mut loaded_once = false;
        let mut ticker = tokio::time::interval(EXTERNAL_RULE_WATCH_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            ticker.tick().await;

            match refresh_external_rule_files(&state, &mut known_files, initialized, &mut loaded_once)
                .await
            {
                Ok(changed) => {
                    if changed {
                        tracing::info!("External rule files changed; refreshed rule engine");
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to refresh external rule files: {}", e);
                }
            }

            initialized = true;
        }
    });
}

async fn refresh_external_rule_files(
    state: &Arc<AppState>,
    known_files: &mut HashMap<std::path::PathBuf, Option<SystemTime>>,
    initialized: bool,
    loaded_once: &mut bool,
) -> Result<bool> {
    if !*loaded_once {
        ensure_rule_groups_loaded(state).await?;
        *loaded_once = true;
    }

    // Fast path: skip cloning all RuleGroups every second when no group uses
    // external `@file` includes!
    if !state.rule_engine.has_external_includes() && known_files.is_empty() {
        return Ok(false);
    }

    let groups = state.rule_engine.get_all_groups();
    let current_files = external_rule_file_snapshot(&groups);

    if !initialized {
        *known_files = current_files;
        return Ok(false);
    }

    if *known_files == current_files {
        return Ok(false);
    }

    for mut group in groups {
        match parse_rules_with_external_includes(&group.raw_content, None) {
            Ok((rules, inline_values)) => {
                group.rules = rules;
                group.inline_values = inline_values;
                state.rule_engine.upsert_group(group);
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to refresh rule group from external files; keeping previous parsed rules: {}",
                    e
                );
            }
        }
    }

    *known_files = current_files;

    state.emit_ui("rules-external-files-changed", ());
    crate::rule_events::notify_rule_groups_changed(state).await;

    Ok(true)
}

async fn ensure_rule_groups_loaded(state: &Arc<AppState>) -> Result<()> {
    if !state.rule_engine.get_all_groups().is_empty() {
        return Ok(());
    }

    let db = state.get_database().await?;
    let groups = db.get_rule_groups().await?;
    for group in groups {
        state.rule_engine.upsert_group(group);
    }
    Ok(())
}

fn external_rule_file_snapshot(
    groups: &[RuleGroup],
) -> HashMap<std::path::PathBuf, Option<SystemTime>> {
    groups
        .iter()
        .flat_map(|group| collect_external_include_files(&group.raw_content, None))
        .map(|path| {
            let modified = std::fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .ok();
            (path, modified)
        })
        .collect()
}

/// Check if any enabled rule group has a debug:// action
#[tauri::command]
pub async fn has_active_debug_rules(state: State<'_, Arc<AppState>>) -> Result<bool> {
    Ok(state.rule_engine.has_active_debug_rules())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_collect_parse_warnings_for_unsupported_protocols() {
        let content = "\nexample.com host://127.0.0.1\napi.example.com style://dark\n";
        let result = parse_rules_for_editor(content);

        assert!(result.success);
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].line, 3);
        assert_eq!(
            result.warnings[0].message,
            "Unsupported Whistle protocol: style://dark"
        );
        assert_eq!(result.warnings[0].content, "api.example.com style://dark");
    }

    #[test]
    fn editor_parse_reports_invalid_lines_and_keeps_valid_ones() {
        let content = "``` body.json\n{}\n```\na.com statusCode://abc\nb.com ua://x bogus\nc.com";
        let result = parse_rules_for_editor(content);

        assert!(!result.success);
        assert_eq!(result.rules.len(), 1);
        let lines: Vec<_> = result.errors.iter().map(|e| e.line).collect();
        assert_eq!(lines, [4, 6]);
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].line, 5);
    }

    #[test]
    fn editor_parse_reports_problems_in_included_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("included.txt");
        std::fs::write(&file, "a.com reqDelay://soon\nb.com reqDelay://5\n").unwrap();
        let content = format!("c.com ua://x\nincludeFile://{}", file.display());
        let result = parse_rules_for_editor(&content);

        assert_eq!(result.rules.len(), 2);
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].line, 2);
    }

    #[test]
    fn parses_official_whistle_export_order_and_folders() {
        let export = r#"{
          "Default": "example.com host://127.0.0.1",
          "\rLocal development": "",
          "API routes": "api.example.com host://127.0.0.1:3000",
          "Frontend": ["cdn.example.com file:///tmp/dist", "app.example.com debug://"],
          "": ["Default", "\rLocal development", "API routes", "Frontend"]
        }"#;

        let groups = parse_whistle_import_document(export, "fallback".into()).unwrap();

        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].name, "Default");
        assert_eq!(groups[0].folder, None);
        assert_eq!(groups[1].name, "API routes");
        assert_eq!(groups[1].folder.as_deref(), Some("Local development"));
        assert_eq!(groups[2].name, "Frontend");
        assert_eq!(
            groups[2].raw_content,
            "cdn.example.com file:///tmp/dist\napp.example.com debug://"
        );
    }

    #[test]
    fn parses_extended_whistle_items_and_order_object() {
        let export = r#"{
          "Disabled": {"rules": ["example.com statusCode://503"], "enable": false},
          "Enabled": {"rules": "example.com statusCode://200", "enable": true},
          "": {"list": ["Enabled", "Disabled"]}
        }"#;

        let groups = parse_whistle_import_document(export, "fallback".into()).unwrap();

        assert_eq!(
            groups
                .iter()
                .map(|group| group.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Enabled", "Disabled"]
        );
        assert!(groups[0].enabled);
        assert!(!groups[1].enabled);
        assert_eq!(groups[1].raw_content, "example.com statusCode://503");
    }

    #[test]
    fn keeps_plain_text_imports_byte_for_byte_after_bom_removal() {
        let content = "# local rules\r\nexample.com host://127.0.0.1\r\n";

        let groups = parse_whistle_import_document(content, "Whistle: local".into()).unwrap();

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "Whistle: local");
        assert_eq!(groups[0].raw_content, content);
    }
}
