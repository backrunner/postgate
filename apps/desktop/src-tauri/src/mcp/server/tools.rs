use super::inputs::{
    build_adhoc_saved_request, build_request_body, map_to_kv_pairs, AuditEventsInput,
    CaptureBodyToolInput, CaptureDiffInput, CaptureExportHarInput, CaptureGetInput,
    CaptureSearchToolInput, CaptureWaitToolInput, ClearHistoryBeforeInput, ConsoleLogsInput,
    CreateCollectionInput, CreateSavedRequestInput, DebugCdpSendInput, DebugEvalJsInput,
    DebugStartInput, DeleteCollectionInput, GetStreamMessagesInput, IdInput,
    ImportCaptureReplayInput, ImportWhistleToolInput, ListSavedRequestsInput, ListStreamsInput,
    MoveRequestInput, OptionalSessionInput, PathInput, PluginIdInput, PluginInstallNpmInput,
    PluginInstallPathInput, PluginLoadInput, PluginReloadInput, PluginToggleInput,
    ProfileExportToolInput, ProfileImportToolInput, RenameValueInput, ReplayExecuteInput,
    ReplayHistoryInput, RuleExplainToolInput, RuleGroupLookupInput, RuleLinesInput, SaveValueInput,
    SessionInput, SetPersistenceInput, StartProxyInput, SyncSaveSettingsInput,
    ToggleRuleGroupInput, UpdateCollectionInput, UpdateSavedRequestInput, UpsertRuleGroupInput,
    ValidateRulesInput, ValueNameInput, WaitStreamMessageInput,
};
use super::util::to_json;
use super::PostGateMcpServer;
use crate::commands::profile::{ImportOptions, ProfileExportInput, ProfileImportInput, ProfileOptions};
use crate::commands::rules::WhistleImportInput;
use crate::proxy::ProxyConfig;
use crate::replay::SavedRequest;
use crate::rules::RuleGroup;
use rmcp::{
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    tool, tool_router,
};
use serde_json::json;

pub(super) fn tool_router() -> ToolRouter<PostGateMcpServer> {
    PostGateMcpServer::tool_router()
}

#[tool_router]
impl PostGateMcpServer {
    // ==================== Proxy ====================

    #[tool(
        name = "postgate.proxy.status",
        description = "Get PostGate proxy runtime status, listening port, active config, and persistence setting."
    )]
    async fn proxy_status(&self) -> Result<String, String> {
        to_json(self.api.proxy_status().await?)
    }

    #[tool(
        name = "postgate.proxy.start",
        description = "Start the local PostGate MITM proxy server (auto-starts debug server if active debug:// rules exist)."
    )]
    async fn proxy_start(
        &self,
        Parameters(input): Parameters<StartProxyInput>,
    ) -> Result<String, String> {
        let defaults = ProxyConfig::default();
        let config = ProxyConfig {
            port: input.port.unwrap_or(defaults.port),
            enable_http2: input.enable_http2,
            enable_quic: input.enable_quic,
            quic_port: input.quic_port,
            debug_port: input.debug_port.unwrap_or(defaults.debug_port),
            allow_lan: input.allow_lan,
            max_connections_per_host: input
                .max_connections_per_host
                .unwrap_or(defaults.max_connections_per_host),
            connection_idle_timeout: input
                .connection_idle_timeout
                .unwrap_or(defaults.connection_idle_timeout),
        };
        to_json(self.api.start_proxy(config).await?)
    }

    #[tool(
        name = "postgate.proxy.stop",
        description = "Stop the local PostGate proxy server."
    )]
    async fn proxy_stop(&self) -> Result<String, String> {
        to_json(self.api.stop_proxy().await?)
    }

    #[tool(
        name = "postgate.proxy.get_persistence",
        description = "Check whether captured traffic persistence to SQLite is enabled."
    )]
    async fn proxy_get_persistence(&self) -> Result<String, String> {
        to_json(json!({ "enabled": self.api.get_persistence_enabled() }))
    }

    #[tool(
        name = "postgate.proxy.set_persistence",
        description = "Enable or disable captured request persistence to SQLite."
    )]
    async fn proxy_set_persistence(
        &self,
        Parameters(input): Parameters<SetPersistenceInput>,
    ) -> Result<String, String> {
        self.api.set_persistence_enabled(input.enabled);
        to_json(json!({ "enabled": self.api.get_persistence_enabled() }))
    }

    #[tool(
        name = "postgate.proxy.get_local_ips",
        description = "List this computer's IPv4 addresses. Other devices can only reach the proxy at these addresses if it was started with allowLan; opening http://<ip>:<port>/ on the device then shows setup steps and the CA certificate download."
    )]
    async fn proxy_get_local_ips(&self) -> Result<String, String> {
        to_json(self.api.get_local_ips())
    }

    #[tool(
        name = "postgate.proxy.clear_dns_cache",
        description = "Flush the proxy engine's in-memory DNS cache."
    )]
    async fn proxy_clear_dns_cache(&self) -> Result<String, String> {
        to_json(json!({ "cleared": self.api.clear_dns_cache() }))
    }

    // ==================== Rules ====================

    #[tool(
        name = "postgate.rules.list_groups",
        description = "List all Whistle-compatible proxy rule groups."
    )]
    async fn rules_list_groups(&self) -> Result<String, String> {
        to_json(self.api.list_rule_groups().await?)
    }

    #[tool(
        name = "postgate.rules.get_group",
        description = "Get one proxy rule group by id or case-insensitive name."
    )]
    async fn rules_get_group(
        &self,
        Parameters(input): Parameters<RuleGroupLookupInput>,
    ) -> Result<String, String> {
        let group = if let Some(id) = input.id.as_deref().filter(|s| !s.is_empty()) {
            self.api.get_rule_group(id).await?
        } else if let Some(name) = input.name.as_deref().filter(|s| !s.is_empty()) {
            self.api.get_rule_group_by_name(name).await?
        } else {
            return Err("Provide either 'id' or 'name'".to_string());
        };
        to_json(group)
    }

    #[tool(
        name = "postgate.rules.validate",
        description = "Parse and validate Whistle-compatible rule lines without saving."
    )]
    async fn rules_validate(
        &self,
        Parameters(input): Parameters<ValidateRulesInput>,
    ) -> Result<String, String> {
        to_json(self.api.validate_rules(&input.content))
    }

    #[tool(
        name = "postgate.rules.explain",
        description = "Dry-run and explain which active (or candidate) rules match a URL and every transformation they would apply."
    )]
    async fn rules_explain(
        &self,
        Parameters(input): Parameters<RuleExplainToolInput>,
    ) -> Result<String, String> {
        to_json(self.api.explain_rules(input.into()).await?)
    }

    #[tool(
        name = "postgate.rules.has_active_debug",
        description = "Check whether any enabled rule group contains an active debug:// rule."
    )]
    async fn rules_has_active_debug(&self) -> Result<String, String> {
        to_json(json!({ "hasActiveDebugRules": self.api.has_active_debug_rules() }))
    }

    #[tool(
        name = "postgate.rules.upsert_group",
        description = "Create a proxy rule group or replace the rules of an existing one (if id is omitted, matches existing group by name for idempotency). Omitted folder, enabled, and priority keep their existing values."
    )]
    async fn rules_upsert_group(
        &self,
        Parameters(input): Parameters<UpsertRuleGroupInput>,
    ) -> Result<String, String> {
        let now = chrono::Utc::now().timestamp_millis();
        let existing = match input.id.as_deref().filter(|s| !s.is_empty()) {
            Some(id) => self.api.get_rule_group(id).await?,
            None => self.api.get_rule_group_by_name(&input.name).await?,
        };
        let resolved_id = input
            .id
            .filter(|s| !s.is_empty())
            .or_else(|| existing.as_ref().map(|g| g.id.clone()))
            .unwrap_or_default();
        let folder = input
            .folder
            .or_else(|| existing.as_ref().and_then(|g| g.folder.clone()));
        let group = RuleGroup {
            id: resolved_id,
            name: input.name,
            folder,
            enabled: input
                .enabled
                .unwrap_or_else(|| existing.as_ref().is_none_or(|g| g.enabled)),
            priority: input
                .priority
                .unwrap_or_else(|| existing.as_ref().map_or(0, |g| g.priority)),
            rules: vec![],
            raw_content: input.raw_content,
            created_at: existing.map(|group| group.created_at).unwrap_or(now),
            updated_at: now,
            inline_values: Default::default(),
        };
        to_json(self.api.save_rule_group(group).await?)
    }

    #[tool(
        name = "postgate.rules.append_lines",
        description = "Append Whistle rule lines to an existing rule group."
    )]
    async fn rules_append_lines(
        &self,
        Parameters(input): Parameters<RuleLinesInput>,
    ) -> Result<String, String> {
        to_json(self.api.append_rule_lines(&input.id, &input.lines).await?)
    }

    #[tool(
        name = "postgate.rules.remove_lines",
        description = "Remove matching Whistle rule lines from an existing rule group."
    )]
    async fn rules_remove_lines(
        &self,
        Parameters(input): Parameters<RuleLinesInput>,
    ) -> Result<String, String> {
        to_json(self.api.remove_rule_lines(&input.id, &input.lines).await?)
    }

    #[tool(
        name = "postgate.rules.toggle_group",
        description = "Enable or disable a proxy rule group."
    )]
    async fn rules_toggle_group(
        &self,
        Parameters(input): Parameters<ToggleRuleGroupInput>,
    ) -> Result<String, String> {
        to_json(json!({
            "updated": self.api.toggle_rule_group(&input.id, input.enabled).await?
        }))
    }

    #[tool(
        name = "postgate.rules.delete_group",
        description = "Delete a proxy rule group by ID."
    )]
    async fn rules_delete_group(
        &self,
        Parameters(input): Parameters<IdInput>,
    ) -> Result<String, String> {
        to_json(json!({
            "deleted": self.api.delete_rule_group(&input.id).await?
        }))
    }

    #[tool(
        name = "postgate.rules.import_whistle",
        description = "Import rules from a Whistle-exported .txt or .json file."
    )]
    async fn rules_import_whistle(
        &self,
        Parameters(input): Parameters<ImportWhistleToolInput>,
    ) -> Result<String, String> {
        to_json(
            self.api
                .import_whistle_rules(WhistleImportInput {
                    path: input.path,
                    group_name: input.group_name,
                })
                .await?,
        )
    }

    // ==================== Values ====================

    #[tool(name = "postgate.values.list", description = "List all Whistle values.")]
    async fn values_list(&self) -> Result<String, String> {
        to_json(self.api.list_values().await?)
    }

    #[tool(
        name = "postgate.values.get",
        description = "Get one Whistle value by name."
    )]
    async fn values_get(
        &self,
        Parameters(input): Parameters<ValueNameInput>,
    ) -> Result<String, String> {
        to_json(self.api.get_value(&input.name).await?)
    }

    #[tool(
        name = "postgate.values.save",
        description = "Create or update a Whistle value (referenced as {name} inside rules)."
    )]
    async fn values_save(
        &self,
        Parameters(input): Parameters<SaveValueInput>,
    ) -> Result<String, String> {
        to_json(self.api.save_value(&input.name, &input.content).await?)
    }

    #[tool(
        name = "postgate.values.rename",
        description = "Rename an existing Whistle value."
    )]
    async fn values_rename(
        &self,
        Parameters(input): Parameters<RenameValueInput>,
    ) -> Result<String, String> {
        to_json(
            self.api
                .rename_value(&input.old_name, &input.new_name)
                .await?,
        )
    }

    #[tool(
        name = "postgate.values.delete",
        description = "Delete a Whistle value by name."
    )]
    async fn values_delete(
        &self,
        Parameters(input): Parameters<ValueNameInput>,
    ) -> Result<String, String> {
        to_json(json!({ "deleted": self.api.delete_value(&input.name).await? }))
    }

    // ==================== Capture & Streams ====================

    #[tool(
        name = "postgate.capture.search",
        description = "Search live and persisted captured HTTP/HTTPS/WS/SSE requests with rich filters and pagination."
    )]
    async fn capture_search(
        &self,
        Parameters(input): Parameters<CaptureSearchToolInput>,
    ) -> Result<String, String> {
        to_json(self.api.search_captures(input.into()).await?)
    }

    #[tool(
        name = "postgate.capture.get",
        description = "Get full metadata and timing breakdown for a captured request by ID."
    )]
    async fn capture_get(
        &self,
        Parameters(input): Parameters<CaptureGetInput>,
    ) -> Result<String, String> {
        to_json(self.api.get_capture(&input.id, input.redact).await?)
    }

    #[tool(
        name = "postgate.capture.wait",
        description = "Wait in real time for a captured request matching filter criteria (event-driven, no polling required)."
    )]
    async fn capture_wait(
        &self,
        Parameters(input): Parameters<CaptureWaitToolInput>,
    ) -> Result<String, String> {
        to_json(self.api.wait_for_capture(input.into()).await?)
    }

    #[tool(
        name = "postgate.capture.get_body",
        description = "Read a captured request or response body (auto UTF-8 or base64 with SHA-256 digest)."
    )]
    async fn capture_get_body(
        &self,
        Parameters(input): Parameters<CaptureBodyToolInput>,
    ) -> Result<String, String> {
        to_json(self.api.get_capture_body(input.try_into()?).await?)
    }

    #[tool(
        name = "postgate.capture.diff",
        description = "Compare two captured requests side by side (status, duration, header diffs, body SHA-256 equality)."
    )]
    async fn capture_diff(
        &self,
        Parameters(input): Parameters<CaptureDiffInput>,
    ) -> Result<String, String> {
        to_json(
            self.api
                .diff_captures(&input.left_id, &input.right_id, input.redact)
                .await?,
        )
    }

    #[tool(
        name = "postgate.capture.to_curl",
        description = "Generate a ready-to-run shell curl command reproducing a captured request."
    )]
    async fn capture_to_curl(
        &self,
        Parameters(input): Parameters<CaptureGetInput>,
    ) -> Result<String, String> {
        let curl = self.api.capture_to_curl(&input.id, input.redact).await?;
        to_json(json!({ "id": input.id, "curl": curl }))
    }

    #[tool(
        name = "postgate.capture.export_har",
        description = "Export specified or filtered captured requests as a HAR 1.2 JSON archive."
    )]
    async fn capture_export_har(
        &self,
        Parameters(input): Parameters<CaptureExportHarInput>,
    ) -> Result<String, String> {
        let har = self
            .api
            .export_har(
                input.ids,
                input.search.map(Into::into),
                input.include_bodies,
                input.redact,
            )
            .await?;
        to_json(har)
    }

    #[tool(
        name = "postgate.capture.history_count",
        description = "Count persisted captured requests stored in SQLite."
    )]
    async fn capture_history_count(&self) -> Result<String, String> {
        to_json(json!({ "count": self.api.get_captured_history_count().await? }))
    }

    #[tool(
        name = "postgate.capture.clear_memory",
        description = "Clear in-memory captured requests, bodies, and stream buffers (keeps SQLite history)."
    )]
    async fn capture_clear_memory(&self) -> Result<String, String> {
        self.api.clear_capture_memory().await;
        to_json(json!({ "cleared": true, "scope": "memory" }))
    }

    #[tool(
        name = "postgate.capture.clear_history",
        description = "Clear all in-memory and persisted SQLite captured requests, bodies, and streams."
    )]
    async fn capture_clear_history(&self) -> Result<String, String> {
        self.api.clear_capture_history().await?;
        to_json(json!({ "cleared": true, "scope": "all" }))
    }

    #[tool(
        name = "postgate.capture.clear_history_before",
        description = "Delete persisted captured requests older than a given epoch ms timestamp."
    )]
    async fn capture_clear_history_before(
        &self,
        Parameters(input): Parameters<ClearHistoryBeforeInput>,
    ) -> Result<String, String> {
        let deleted = self
            .api
            .clear_capture_history_before(input.before_timestamp)
            .await?;
        to_json(json!({ "deleted": deleted }))
    }

    #[tool(
        name = "postgate.capture.list_streams",
        description = "List recent WebSocket and SSE streaming sessions captured by the proxy."
    )]
    async fn capture_list_streams(
        &self,
        Parameters(input): Parameters<ListStreamsInput>,
    ) -> Result<String, String> {
        to_json(self.api.list_streams(input.limit))
    }

    #[tool(
        name = "postgate.capture.get_stream_messages",
        description = "Read paginated WebSocket frames or SSE events for a captured stream connectionId."
    )]
    async fn capture_get_stream_messages(
        &self,
        Parameters(input): Parameters<GetStreamMessagesInput>,
    ) -> Result<String, String> {
        to_json(
            self.api
                .get_stream_messages(&input.connection_id, input.offset, input.limit),
        )
    }

    #[tool(
        name = "postgate.capture.wait_stream_message",
        description = "Wait in real time for the next WebSocket frame or SSE event matching optional connectionId/contains filter."
    )]
    async fn capture_wait_stream_message(
        &self,
        Parameters(input): Parameters<WaitStreamMessageInput>,
    ) -> Result<String, String> {
        let matched = self
            .api
            .wait_stream_message(
                input.connection_id.as_deref(),
                input.contains.as_deref(),
                input.timeout_ms,
            )
            .await;
        match matched {
            Some((connection_id, message)) => to_json(json!({
                "matched": true,
                "timedOut": false,
                "connectionId": connection_id,
                "message": message,
            })),
            None => to_json(json!({
                "matched": false,
                "timedOut": true,
            })),
        }
    }

    // ==================== Replay ====================

    #[tool(
        name = "postgate.replay.get_tree",
        description = "Get the full hierarchical Replay collection tree and root saved requests."
    )]
    async fn replay_get_tree(&self) -> Result<String, String> {
        to_json(self.api.get_collection_tree().await?)
    }

    #[tool(
        name = "postgate.replay.list_collections",
        description = "List all Replay collections."
    )]
    async fn replay_list_collections(&self) -> Result<String, String> {
        to_json(self.api.get_collections().await?)
    }

    #[tool(
        name = "postgate.replay.create_collection",
        description = "Create a new Replay collection folder."
    )]
    async fn replay_create_collection(
        &self,
        Parameters(input): Parameters<CreateCollectionInput>,
    ) -> Result<String, String> {
        to_json(
            self.api
                .create_collection(input.name, input.parent_id)
                .await?,
        )
    }

    #[tool(
        name = "postgate.replay.update_collection",
        description = "Rename or reparent an existing Replay collection."
    )]
    async fn replay_update_collection(
        &self,
        Parameters(input): Parameters<UpdateCollectionInput>,
    ) -> Result<String, String> {
        let parent_update = if input.move_to_root {
            Some(None)
        } else {
            input.parent_id.map(Some)
        };
        to_json(
            self.api
                .update_collection(&input.id, input.name, parent_update)
                .await?,
        )
    }

    #[tool(
        name = "postgate.replay.delete_collection",
        description = "Delete a Replay collection (optionally deleting its contents or moving them to root)."
    )]
    async fn replay_delete_collection(
        &self,
        Parameters(input): Parameters<DeleteCollectionInput>,
    ) -> Result<String, String> {
        self.api
            .delete_collection(&input.id, input.delete_contents)
            .await?;
        to_json(json!({ "deleted": true }))
    }

    #[tool(
        name = "postgate.replay.list_requests",
        description = "List saved Replay requests (optionally filtered to one collectionId)."
    )]
    async fn replay_list_requests(
        &self,
        Parameters(input): Parameters<ListSavedRequestsInput>,
    ) -> Result<String, String> {
        to_json(
            self.api
                .get_saved_requests(input.collection_id.as_deref())
                .await?,
        )
    }

    #[tool(
        name = "postgate.replay.get_request",
        description = "Get one saved Replay request by ID."
    )]
    async fn replay_get_request(
        &self,
        Parameters(input): Parameters<IdInput>,
    ) -> Result<String, String> {
        to_json(self.api.get_saved_request(&input.id).await?)
    }

    #[tool(
        name = "postgate.replay.create_request",
        description = "Create a new saved Replay request."
    )]
    async fn replay_create_request(
        &self,
        Parameters(input): Parameters<CreateSavedRequestInput>,
    ) -> Result<String, String> {
        let body = build_request_body(input.body, input.content_type, input.raw_body)?;
        let req = SavedRequest {
            id: String::new(),
            name: input.name,
            collection_id: input.collection_id,
            method: input.method.to_ascii_uppercase(),
            url: input.url,
            headers: map_to_kv_pairs(input.headers),
            query_params: map_to_kv_pairs(input.query_params),
            body,
            created_at: 0,
            updated_at: 0,
        };
        to_json(self.api.create_saved_request(req).await?)
    }

    #[tool(
        name = "postgate.replay.update_request",
        description = "Patch fields on an existing saved Replay request."
    )]
    async fn replay_update_request(
        &self,
        Parameters(input): Parameters<UpdateSavedRequestInput>,
    ) -> Result<String, String> {
        let mut req = self
            .api
            .get_saved_request(&input.id)
            .await?
            .ok_or_else(|| format!("Saved request '{}' not found", input.id))?;
        if let Some(name) = input.name {
            req.name = name;
        }
        if input.move_to_root {
            req.collection_id = None;
        } else if let Some(cid) = input.collection_id {
            req.collection_id = Some(cid);
        }
        if let Some(method) = input.method {
            req.method = method.to_ascii_uppercase();
        }
        if let Some(url) = input.url {
            req.url = url;
        }
        if let Some(headers) = input.headers {
            req.headers = map_to_kv_pairs(headers);
        }
        if let Some(query_params) = input.query_params {
            req.query_params = map_to_kv_pairs(query_params);
        }
        if input.body.is_some() || input.raw_body.is_some() {
            req.body = build_request_body(input.body, input.content_type, input.raw_body)?;
        }
        to_json(self.api.update_saved_request(req).await?)
    }

    #[tool(
        name = "postgate.replay.delete_request",
        description = "Delete a saved Replay request by ID."
    )]
    async fn replay_delete_request(
        &self,
        Parameters(input): Parameters<IdInput>,
    ) -> Result<String, String> {
        self.api.delete_saved_request(&input.id).await?;
        to_json(json!({ "deleted": true }))
    }

    #[tool(
        name = "postgate.replay.move_request",
        description = "Move a saved Replay request into another collection (or root if collectionId is omitted)."
    )]
    async fn replay_move_request(
        &self,
        Parameters(input): Parameters<MoveRequestInput>,
    ) -> Result<String, String> {
        self.api
            .move_request(&input.request_id, input.collection_id.as_deref())
            .await?;
        to_json(json!({ "moved": true }))
    }

    #[tool(
        name = "postgate.replay.duplicate_request",
        description = "Duplicate an existing saved Replay request."
    )]
    async fn replay_duplicate_request(
        &self,
        Parameters(input): Parameters<IdInput>,
    ) -> Result<String, String> {
        to_json(self.api.duplicate_request(&input.id).await?)
    }

    #[tool(
        name = "postgate.replay.execute",
        description = "Execute a saved request by savedRequestId, or send an ad-hoc HTTP request (optionally routed through PostGate's local proxy via throughProxy=true)."
    )]
    async fn replay_execute(
        &self,
        Parameters(input): Parameters<ReplayExecuteInput>,
    ) -> Result<String, String> {
        let through_proxy = input.through_proxy;
        let response = if let Some(saved_id) = input
            .saved_request_id
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            self.api
                .execute_saved_request_by_id(saved_id, through_proxy)
                .await?
        } else {
            let request = build_adhoc_saved_request(input)?;
            self.api
                .execute_replay_with_options(request, through_proxy)
                .await?
        };
        to_json(response)
    }

    #[tool(
        name = "postgate.replay.import_capture",
        description = "Import a captured proxy request (including headers, query params, and request body) into Replay."
    )]
    async fn replay_import_capture(
        &self,
        Parameters(input): Parameters<ImportCaptureReplayInput>,
    ) -> Result<String, String> {
        to_json(
            self.api
                .import_capture_to_replay(&input.id, input.collection_id)
                .await?,
        )
    }

    #[tool(
        name = "postgate.replay.history",
        description = "Get recent Replay execution history entries."
    )]
    async fn replay_history(
        &self,
        Parameters(input): Parameters<ReplayHistoryInput>,
    ) -> Result<String, String> {
        to_json(self.api.get_request_history(input.limit).await?)
    }

    #[tool(
        name = "postgate.replay.clear_history",
        description = "Clear all Replay execution history."
    )]
    async fn replay_clear_history(&self) -> Result<String, String> {
        self.api.clear_request_history().await?;
        to_json(json!({ "cleared": true }))
    }

    // ==================== Debug & Live CDP ====================

    #[tool(
        name = "postgate.debug.status",
        description = "Get Chobitsu CDP debug server status, port, and connected session count."
    )]
    async fn debug_status(&self) -> Result<String, String> {
        to_json(self.api.debug_status().await?)
    }

    #[tool(
        name = "postgate.debug.start",
        description = "Start the Chobitsu CDP debug WebSocket server."
    )]
    async fn debug_start(
        &self,
        Parameters(input): Parameters<DebugStartInput>,
    ) -> Result<String, String> {
        self.api.start_debug_server(input.port).await?;
        to_json(self.api.debug_status().await?)
    }

    #[tool(
        name = "postgate.debug.stop",
        description = "Stop the Chobitsu CDP debug WebSocket server."
    )]
    async fn debug_stop(&self) -> Result<String, String> {
        self.api.stop_debug_server().await;
        to_json(self.api.debug_status().await?)
    }

    #[tool(
        name = "postgate.debug.sessions",
        description = "List all connected browser debug sessions."
    )]
    async fn debug_sessions(&self) -> Result<String, String> {
        to_json(self.api.debug_sessions())
    }

    #[tool(
        name = "postgate.debug.console_logs",
        description = "List captured browser console logs (optionally filtered by sessionId) in chronological order. limit keeps the newest logs; offset (with sessionId) pages further back."
    )]
    async fn debug_console_logs(
        &self,
        Parameters(input): Parameters<ConsoleLogsInput>,
    ) -> Result<String, String> {
        to_json(
            self.api
                .console_logs(input.session_id.as_deref(), input.limit, input.offset),
        )
    }

    #[tool(
        name = "postgate.debug.clear_console_logs",
        description = "Clear captured browser console logs for one session or all sessions. Sessions, page errors, and network logs are kept."
    )]
    async fn debug_clear_console_logs(
        &self,
        Parameters(input): Parameters<OptionalSessionInput>,
    ) -> Result<String, String> {
        self.api.clear_console_logs(input.session_id.as_deref());
        to_json(json!({ "cleared": true }))
    }

    #[tool(
        name = "postgate.debug.page_errors",
        description = "List uncaught JavaScript errors and unhandled promise rejections for a debug session."
    )]
    async fn debug_page_errors(
        &self,
        Parameters(input): Parameters<SessionInput>,
    ) -> Result<String, String> {
        to_json(self.api.page_errors(&input.session_id))
    }

    #[tool(
        name = "postgate.debug.network_requests",
        description = "List in-page fetch/XHR network requests recorded for a debug session."
    )]
    async fn debug_network_requests(
        &self,
        Parameters(input): Parameters<SessionInput>,
    ) -> Result<String, String> {
        to_json(self.api.network_requests(&input.session_id))
    }

    #[tool(
        name = "postgate.debug.clear_all",
        description = "Clear all debug sessions, console logs, page errors, and network logs."
    )]
    async fn debug_clear_all(&self) -> Result<String, String> {
        self.api.clear_all_debug_data();
        to_json(json!({ "cleared": true }))
    }

    #[tool(
        name = "postgate.debug.remove_session",
        description = "Remove one debug session and its logs."
    )]
    async fn debug_remove_session(
        &self,
        Parameters(input): Parameters<SessionInput>,
    ) -> Result<String, String> {
        self.api.remove_debug_session(&input.session_id);
        to_json(json!({ "removed": true }))
    }

    #[tool(
        name = "postgate.debug.cdp_send",
        description = "Send any Chrome DevTools Protocol (CDP) command (e.g. DOM.getDocument, Runtime.evaluate, CSS.getMatchedStylesForNode) to a live debug session."
    )]
    async fn debug_cdp_send(
        &self,
        Parameters(input): Parameters<DebugCdpSendInput>,
    ) -> Result<String, String> {
        let params = input.params.unwrap_or_else(|| json!({}));
        let res = self
            .api
            .debug_cdp_send(&input.session_id, &input.method, params, input.timeout_ms)
            .await?;
        to_json(res)
    }

    #[tool(
        name = "postgate.debug.eval_js",
        description = "Evaluate a JavaScript expression inside a connected browser debug session via CDP Runtime.evaluate."
    )]
    async fn debug_eval_js(
        &self,
        Parameters(input): Parameters<DebugEvalJsInput>,
    ) -> Result<String, String> {
        let res = self
            .api
            .debug_eval_js(
                &input.session_id,
                &input.expression,
                input.await_promise,
                input.return_by_value,
                input.timeout_ms,
            )
            .await?;
        to_json(res)
    }

    // ==================== Certificates ====================

    #[tool(
        name = "postgate.cert.get",
        description = "Get PostGate Root CA certificate PEM, installation status, disk paths, and leaf certificate cache stats."
    )]
    async fn cert_get(&self) -> Result<String, String> {
        to_json(self.api.get_ca_certificate()?)
    }

    #[tool(
        name = "postgate.cert.install",
        description = "Install and trust PostGate's Root CA certificate into the local OS trust store."
    )]
    async fn cert_install(&self) -> Result<String, String> {
        to_json(json!({ "installed": self.api.install_ca_certificate()? }))
    }

    #[tool(
        name = "postgate.cert.export",
        description = "Export PostGate's Root CA certificate PEM to a local file path."
    )]
    async fn cert_export(
        &self,
        Parameters(input): Parameters<PathInput>,
    ) -> Result<String, String> {
        to_json(json!({
            "exported": self.api.export_ca_certificate(&input.path)?,
            "path": input.path
        }))
    }

    #[tool(
        name = "postgate.cert.clear_cache",
        description = "Clear the in-memory generated leaf certificate & TLS ServerConfig cache."
    )]
    async fn cert_clear_cache(&self) -> Result<String, String> {
        to_json(json!({ "cleared": self.api.clear_cert_cache()? }))
    }

    // ==================== Plugins ====================

    #[tool(
        name = "postgate.plugins.list",
        description = "List all discovered and loaded PostGate plugins."
    )]
    async fn plugins_list(&self) -> Result<String, String> {
        to_json(self.api.list_plugins().await?)
    }

    #[tool(
        name = "postgate.plugins.discover",
        description = "Scan the plugins directory to discover newly added plugins."
    )]
    async fn plugins_discover(&self) -> Result<String, String> {
        to_json(self.api.discover_plugins().await?)
    }

    #[tool(
        name = "postgate.plugins.get",
        description = "Get metadata and runtime state of one plugin by pluginId."
    )]
    async fn plugins_get(
        &self,
        Parameters(input): Parameters<PluginIdInput>,
    ) -> Result<String, String> {
        to_json(self.api.get_plugin(&input.plugin_id).await?)
    }

    #[tool(
        name = "postgate.plugins.load",
        description = "Load and start a plugin's V8 runtime with optional key-value config."
    )]
    async fn plugins_load(
        &self,
        Parameters(input): Parameters<PluginLoadInput>,
    ) -> Result<String, String> {
        self.api.load_plugin(&input.plugin_id, input.config).await?;
        to_json(json!({ "loaded": true, "pluginId": input.plugin_id }))
    }

    #[tool(
        name = "postgate.plugins.unload",
        description = "Unload and stop a running plugin."
    )]
    async fn plugins_unload(
        &self,
        Parameters(input): Parameters<PluginIdInput>,
    ) -> Result<String, String> {
        self.api.unload_plugin(&input.plugin_id).await?;
        to_json(json!({ "unloaded": true, "pluginId": input.plugin_id }))
    }

    #[tool(
        name = "postgate.plugins.toggle",
        description = "Enable or disable a plugin."
    )]
    async fn plugins_toggle(
        &self,
        Parameters(input): Parameters<PluginToggleInput>,
    ) -> Result<String, String> {
        self.api
            .toggle_plugin(&input.plugin_id, input.enabled)
            .await?;
        to_json(json!({ "pluginId": input.plugin_id, "enabled": input.enabled }))
    }

    #[tool(
        name = "postgate.plugins.reload",
        description = "Reload a plugin runtime cleanly (preserving saved config unless overridden)."
    )]
    async fn plugins_reload(
        &self,
        Parameters(input): Parameters<PluginReloadInput>,
    ) -> Result<String, String> {
        self.api
            .reload_plugin(&input.plugin_id, input.config)
            .await?;
        to_json(json!({ "reloaded": true, "pluginId": input.plugin_id }))
    }

    #[tool(
        name = "postgate.plugins.panels",
        description = "List UI panels registered by loaded plugins."
    )]
    async fn plugins_panels(&self) -> Result<String, String> {
        to_json(self.api.get_plugin_panels().await?)
    }

    #[tool(
        name = "postgate.plugins.get_dir",
        description = "Get the filesystem directory where PostGate plugins are installed."
    )]
    async fn plugins_get_dir(&self) -> Result<String, String> {
        to_json(json!({ "dir": self.api.get_plugins_dir() }))
    }

    #[tool(
        name = "postgate.plugins.install_npm",
        description = "Install a PostGate plugin from an npm package name."
    )]
    async fn plugins_install_npm(
        &self,
        Parameters(input): Parameters<PluginInstallNpmInput>,
    ) -> Result<String, String> {
        to_json(self.api.install_plugin_from_npm(input.package_name).await?)
    }

    #[tool(
        name = "postgate.plugins.install_path",
        description = "Install a PostGate plugin from a local directory containing package.json (archives are not supported; unpack them first)."
    )]
    async fn plugins_install_path(
        &self,
        Parameters(input): Parameters<PluginInstallPathInput>,
    ) -> Result<String, String> {
        to_json(self.api.install_plugin_from_path(input.source_path).await?)
    }

    #[tool(
        name = "postgate.plugins.uninstall",
        description = "Uninstall a PostGate plugin by pluginId."
    )]
    async fn plugins_uninstall(
        &self,
        Parameters(input): Parameters<PluginIdInput>,
    ) -> Result<String, String> {
        self.api.uninstall_plugin(input.plugin_id.clone()).await?;
        to_json(json!({ "uninstalled": true, "pluginId": input.plugin_id }))
    }

    // ==================== Profiles & Cloud Sync ====================

    #[tool(
        name = "postgate.profile.inspect",
        description = "Inspect a PostGate profile JSON backup file and return its contents summary."
    )]
    async fn profile_inspect(
        &self,
        Parameters(input): Parameters<PathInput>,
    ) -> Result<String, String> {
        to_json(self.api.inspect_profile(&input.path).await?)
    }

    #[tool(
        name = "postgate.profile.export",
        description = "Export rules, values, replay collections, saved sync settings, and optionally the CA certificate with its private key into a profile JSON file. Each included section also needs its own scope (rules:read, values:read, replay:read, cert:write). App settings live in the desktop UI and cannot be exported here."
    )]
    async fn profile_export(
        &self,
        Parameters(input): Parameters<ProfileExportToolInput>,
    ) -> Result<String, String> {
        let export_input = ProfileExportInput {
            path: input.path,
            app_settings: None,
            sync_settings: None,
            options: ProfileOptions {
                include_rules: input.include_rules,
                include_values: input.include_values,
                include_replay: input.include_replay,
                include_certificate: input.include_certificate,
                include_app_settings: input.include_app_settings,
                include_sync_settings: input.include_sync_settings,
            },
        };
        to_json(self.api.export_profile(export_input).await?)
    }

    #[tool(
        name = "postgate.profile.import",
        description = "Import rules, values, replay collections, and optional certificate/sync settings from a profile JSON file. App settings in the file are returned but only the desktop UI can apply them."
    )]
    async fn profile_import(
        &self,
        Parameters(input): Parameters<ProfileImportToolInput>,
    ) -> Result<String, String> {
        let import_input = ProfileImportInput {
            path: input.path,
            options: ImportOptions {
                profile_options: ProfileOptions {
                    include_rules: input.include_rules,
                    include_values: input.include_values,
                    include_replay: input.include_replay,
                    include_certificate: input.include_certificate,
                    include_app_settings: input.include_app_settings,
                    include_sync_settings: input.include_sync_settings,
                },
                replace_existing: input.replace_existing,
            },
        };
        to_json(self.api.import_profile(import_input).await?)
    }

    #[tool(
        name = "postgate.sync.status",
        description = "Get profile cloud sync configuration and remote/local availability status."
    )]
    async fn sync_status(&self) -> Result<String, String> {
        to_json(self.api.get_sync_status().await?)
    }

    #[tool(
        name = "postgate.sync.save_settings",
        description = "Save profile cloud sync configuration (CloudKit / iCloud / WebDAV)."
    )]
    async fn sync_save_settings(
        &self,
        Parameters(input): Parameters<SyncSaveSettingsInput>,
    ) -> Result<String, String> {
        let settings = serde_json::from_value(input.settings)
            .map_err(|e| format!("Invalid SyncSettings payload: {e}"))?;
        to_json(self.api.save_sync_settings(settings).await?)
    }

    #[tool(
        name = "postgate.sync.push",
        description = "Push the current local profile snapshot to the configured cloud sync backend. App settings already in the remote profile are kept."
    )]
    async fn sync_push(&self) -> Result<String, String> {
        to_json(self.api.push_sync_profile(None).await?)
    }

    #[tool(
        name = "postgate.sync.pull",
        description = "Pull and apply the remote profile snapshot from the configured cloud sync backend. Remote app settings are returned but only the desktop UI can apply them."
    )]
    async fn sync_pull(&self) -> Result<String, String> {
        to_json(self.api.pull_sync_profile().await?)
    }

    // ==================== System & MCP Self-Management ====================

    #[tool(
        name = "postgate.system.capabilities",
        description = "Get PostGate version, enabled features (QUIC/CloudKit/iCloud), data/plugins/CA paths, and runtime mode."
    )]
    async fn system_capabilities(&self) -> Result<String, String> {
        to_json(self.api.runtime_capabilities())
    }

    #[tool(
        name = "postgate.system.show_window",
        description = "Bring the PostGate desktop window to the foreground."
    )]
    async fn system_show_window(&self) -> Result<String, String> {
        to_json(json!({ "shown": self.api.show_main_window()? }))
    }

    #[tool(
        name = "postgate.mcp.status",
        description = "Get PostGate MCP server status, endpoint, auto-discovery session file path, and client count."
    )]
    async fn mcp_status(&self) -> Result<String, String> {
        to_json(self.api.mcp_status().await?)
    }

    #[tool(
        name = "postgate.mcp.list_clients",
        description = "List all registered MCP clients and their granted scopes."
    )]
    async fn mcp_list_clients(&self) -> Result<String, String> {
        to_json(self.api.list_mcp_clients().await?)
    }

    #[tool(
        name = "postgate.mcp.audit_events",
        description = "List recent MCP tool/resource audit log events."
    )]
    async fn mcp_audit_events(
        &self,
        Parameters(input): Parameters<AuditEventsInput>,
    ) -> Result<String, String> {
        to_json(self.api.list_mcp_audit_events(input.limit).await?)
    }

    #[tool(
        name = "postgate.mcp.client_config",
        description = "Get ready-to-paste MCP client connection snippets (Streamable HTTP and stdio)."
    )]
    async fn mcp_client_config(&self) -> Result<String, String> {
        to_json(self.api.get_mcp_client_config().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::PostGateApi;
    use crate::state::AppState;
    use std::sync::Arc;

    #[tokio::test]
    async fn upsert_rule_group_keeps_omitted_fields() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_headless(dir.path().to_path_buf()).unwrap());
        let server = PostGateMcpServer::new(PostGateApi::new(state));
        let upsert = |args: serde_json::Value| {
            let server = &server;
            async move {
                let input = serde_json::from_value(args).unwrap();
                let raw = server.rules_upsert_group(Parameters(input)).await.unwrap();
                serde_json::from_str::<serde_json::Value>(&raw).unwrap()
            }
        };
        let rules = "a.test statusCode://204";

        let created = upsert(json!({ "name": "g", "rawContent": rules })).await;
        assert_eq!(created["enabled"], json!(true));
        assert_eq!(created["priority"], json!(0));

        upsert(json!({ "name": "g", "rawContent": "", "enabled": false, "priority": 7 })).await;
        let updated = upsert(json!({ "name": "g", "rawContent": rules })).await;
        assert_eq!(updated["id"], created["id"]);
        assert_eq!(updated["enabled"], json!(false));
        assert_eq!(updated["priority"], json!(7));
    }
}
