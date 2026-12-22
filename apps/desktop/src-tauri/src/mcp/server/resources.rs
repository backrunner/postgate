use super::util::{resource, resource_template, to_value};
use super::PostGateMcpServer;
use crate::api::CaptureSearchInput;
use rmcp::{
    model::{
        GetPromptRequestParams, GetPromptResponse, GetPromptResult, Implementation,
        ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
        PaginatedRequestParams, Prompt, PromptArgument, PromptMessage, ReadResourceRequestParams,
        ReadResourceResponse, ReadResourceResult, ResourceContents, Role, ServerCapabilities,
        ServerConfig,
    },
    service::RequestContext,
    tool_handler, ErrorData, RoleServer, ServerHandler,
};

#[tool_handler(router = self.tool_router)]
impl ServerHandler for PostGateMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("postgate", env!("CARGO_PKG_VERSION")))
        .with_instructions(
            "PostGate full-domain MCP server: inspect and control local MITM proxy, Whistle rules (with dry-run explain), values, live captures & WS/SSE streams, event-driven request waiting, Replay collections & execution, live Chobitsu CDP/JS debugging, CA certificates, V8 plugins, and profile sync.",
        )
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult {
            resources: vec![
                resource(
                    "postgate://proxy/status",
                    "Proxy Status",
                    "Current proxy status, port, config, and persistence flag.",
                ),
                resource(
                    "postgate://rules/groups",
                    "Rule Groups",
                    "All Whistle-compatible proxy rule groups and their parsed rules.",
                ),
                resource(
                    "postgate://values/all",
                    "Values",
                    "All Whistle key-value entries referenced via {name} in rules.",
                ),
                resource(
                    "postgate://captures/recent",
                    "Recent Captures",
                    "Most recent 50 captured HTTP/HTTPS/WS/SSE requests (redacted).",
                ),
                resource(
                    "postgate://streams/recent",
                    "Recent Streams",
                    "Most recent WebSocket and SSE streaming sessions.",
                ),
                resource(
                    "postgate://replay/tree",
                    "Replay Tree",
                    "Full Replay collection hierarchy and saved requests.",
                ),
                resource(
                    "postgate://debug/sessions",
                    "Debug Sessions",
                    "Connected browser Chobitsu CDP debug sessions.",
                ),
                resource(
                    "postgate://cert/ca",
                    "CA Certificate",
                    "PostGate Root CA certificate status, PEM, disk paths, and leaf cache stats.",
                ),
                resource(
                    "postgate://plugins/list",
                    "Plugins",
                    "All discovered and loaded PostGate plugins.",
                ),
                resource(
                    "postgate://system/capabilities",
                    "System Capabilities",
                    "PostGate version, feature flags, and local data/CA/plugin paths.",
                ),
                resource(
                    "postgate://mcp/audit",
                    "MCP Audit Log",
                    "Recent 100 MCP authentication and tool/resource audit events.",
                ),
            ],
            ..Default::default()
        })
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult {
            resource_templates: vec![
                resource_template(
                    "postgate://captures/{id}",
                    "Captured Request Detail",
                    "Full metadata and phase timings for one captured request ID.",
                ),
                resource_template(
                    "postgate://rules/groups/{id}",
                    "Rule Group Detail",
                    "One Whistle rule group by ID.",
                ),
                resource_template(
                    "postgate://values/{name}",
                    "Value Detail",
                    "One Whistle value entry by name.",
                ),
                resource_template(
                    "postgate://streams/{connectionId}",
                    "Stream Messages",
                    "Captured WebSocket frames or SSE events for a stream connectionId.",
                ),
                resource_template(
                    "postgate://replay/requests/{id}",
                    "Saved Replay Request",
                    "One saved Replay request definition by ID.",
                ),
                resource_template(
                    "postgate://debug/sessions/{id}/logs",
                    "Debug Session Logs",
                    "Console logs, page errors, and network requests for a connected debug session.",
                ),
            ],
            ..Default::default()
        })
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let uri = request.uri;
        let value = match uri.as_str() {
            "postgate://proxy/status" => to_value(self.api.proxy_status().await),
            "postgate://rules/groups" => to_value(self.api.list_rule_groups().await),
            "postgate://values/all" => to_value(self.api.list_values().await),
            "postgate://captures/recent" => to_value(
                self.api
                    .search_captures(CaptureSearchInput::default())
                    .await,
            ),
            "postgate://streams/recent" => serde_json::to_value(self.api.list_streams(Some(50)))
                .map_err(|e| ErrorData::internal_error(e.to_string(), None)),
            "postgate://replay/tree" => to_value(self.api.get_collection_tree().await),
            "postgate://debug/sessions" => serde_json::to_value(self.api.debug_sessions())
                .map_err(|e| ErrorData::internal_error(e.to_string(), None)),
            "postgate://cert/ca" => to_value(self.api.get_ca_certificate()),
            "postgate://plugins/list" => to_value(self.api.list_plugins().await),
            "postgate://system/capabilities" => {
                serde_json::to_value(self.api.runtime_capabilities())
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))
            }
            "postgate://mcp/audit" => to_value(self.api.list_mcp_audit_events(Some(100)).await),
            _ if uri.starts_with("postgate://captures/") => {
                let id = uri.trim_start_matches("postgate://captures/");
                to_value(self.api.get_capture(id, true).await)
            }
            _ if uri.starts_with("postgate://rules/groups/") => {
                let id = uri.trim_start_matches("postgate://rules/groups/");
                to_value(self.api.get_rule_group(id).await)
            }
            _ if uri.starts_with("postgate://values/") => {
                let name = uri.trim_start_matches("postgate://values/");
                to_value(self.api.get_value(name).await)
            }
            _ if uri.starts_with("postgate://streams/") => {
                let cid = uri.trim_start_matches("postgate://streams/");
                serde_json::to_value(self.api.get_stream_messages(cid, Some(0), Some(200)))
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))
            }
            _ if uri.starts_with("postgate://replay/requests/") => {
                let id = uri.trim_start_matches("postgate://replay/requests/");
                to_value(self.api.get_saved_request(id).await)
            }
            _ if uri.starts_with("postgate://debug/sessions/") && uri.ends_with("/logs") => {
                let id = uri
                    .trim_start_matches("postgate://debug/sessions/")
                    .trim_end_matches("/logs");
                Ok(serde_json::json!({
                    "sessionId": id,
                    "consoleLogs": self.api.console_logs(Some(id), Some(200), Some(0)),
                    "pageErrors": self.api.page_errors(id),
                    "networkRequests": self.api.network_requests(id),
                }))
            }
            _ => {
                return Err(ErrorData::resource_not_found(
                    format!("Unknown PostGate resource: {uri}"),
                    None,
                ))
            }
        }?;

        let text = serde_json::to_string_pretty(&value)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(ReadResourceResult::new(vec![ResourceContents::text(
            text, uri,
        )
        .with_mime_type("application/json")])
        .into())
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult {
            prompts: vec![
                Prompt::new(
                    "debug-failing-request",
                    Some("Diagnose a failing HTTP/HTTPS request captured by PostGate."),
                    Some(vec![
                        PromptArgument::new("url_or_id")
                            .with_description("Captured request ID or URL substring to inspect.")
                            .with_required(true),
                    ]),
                ),
                Prompt::new(
                    "mock-api-endpoint",
                    Some("Safely create a Whistle rule + Value mock for an API endpoint and verify it."),
                    Some(vec![
                        PromptArgument::new("pattern")
                            .with_description("URL or domain/path pattern to mock (e.g. api.example.com/v1/users).")
                            .with_required(true),
                        PromptArgument::new("response_json")
                            .with_description("JSON response body to return.")
                            .with_required(true),
                    ]),
                ),
                Prompt::new(
                    "setup-local-proxy",
                    Some("Verify CA trust, start the local proxy, and print ready-to-use shell/device proxy settings."),
                    Some(vec![
                        PromptArgument::new("port")
                            .with_description("Desired proxy TCP port (default: 8888).")
                            .with_required(false),
                    ]),
                ),
                Prompt::new(
                    "inspect-page-cdp",
                    Some("Attach to a connected browser page via PostGate Chobitsu CDP to inspect errors, DOM, and runtime state."),
                    Some(vec![
                        PromptArgument::new("url_pattern")
                            .with_description("Optional page URL pattern to enable debug:// injection for.")
                            .with_required(false),
                    ]),
                ),
            ],
            ..Default::default()
        })
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let arg = |key: &str| -> Option<String> {
            request
                .arguments
                .as_ref()
                .and_then(|m| m.get(key))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };

        let (description, prompt_text) = match request.name.as_str() {
            "debug-failing-request" => {
                let target = arg("url_or_id").unwrap_or_else(|| "<recent 4xx/5xx>".into());
                (
                    "Step-by-step workflow to inspect and reproduce a failing request in PostGate",
                    format!(
                        "Investigate the failing request matching `{target}` using PostGate MCP tools:\n\
                         1. Use `postgate.capture.get` (if an ID) or `postgate.capture.search` (with search/statusCodes) to fetch the request metadata and timing breakdown.\n\
                         2. Inspect both request and response bodies with `postgate.capture.get_body`.\n\
                         3. Run `postgate.rules.explain` on the request URL/method to check if any active Whistle rule altered headers, host, or response.\n\
                         4. Use `postgate.replay.execute` with `throughProxy: true` (or `postgate.capture.to_curl`) to verify whether the issue reproduces.\n\
                         5. Summarize the root cause, timing bottleneck (ruleMatchMs/connectMs/waitMs/receiveMs), and recommended fix."
                    ),
                )
            }
            "mock-api-endpoint" => {
                let pattern = arg("pattern").unwrap_or_else(|| "api.example.com/v1/mock".into());
                let body = arg("response_json").unwrap_or_else(|| "{\"ok\":true}".into());
                (
                    "Create and verify a deterministic API mock using Whistle Values + Rules",
                    format!(
                        "Set up a clean mock for `{pattern}` in PostGate:\n\
                         1. Save the mock JSON payload into a named Whistle value via `postgate.values.save` (e.g. `mock_payload.json` with content `{body}`).\n\
                         2. Dry-run the proposed rule (`{pattern} resBody://{{mock_payload.json}} resType://json statusCode://200`) using `postgate.rules.explain` with `candidateRules`.\n\
                         3. Persist the rule using `postgate.rules.upsert_group`.\n\
                         4. Verify live end-to-end by calling `postgate.replay.execute` with `throughProxy: true` against `{pattern}` and checking the returned status and body."
                    ),
                )
            }
            "setup-local-proxy" => {
                let port = arg("port").unwrap_or_else(|| "8888".into());
                (
                    "Bootstrap PostGate local MITM proxy and print client setup commands",
                    format!(
                        "Prepare PostGate on port `{port}`:\n\
                         1. Call `postgate.cert.get` to inspect Root CA status and `certPath`.\n\
                         2. Call `postgate.proxy.status`; if stopped, call `postgate.proxy.start` with `port: {port}`.\n\
                         3. Call `postgate.proxy.get_local_ips` to gather LAN IPv4 addresses. Other devices can only connect if the proxy was started with `allowLan: true`; ask the user before enabling it.\n\
                         4. Present exact `HTTP_PROXY`/`HTTPS_PROXY`/`NODE_EXTRA_CA_CERTS`/`SSL_CERT_FILE` exports and mobile proxy settings."
                    ),
                )
            }
            "inspect-page-cdp" => {
                let pattern = arg("url_pattern").unwrap_or_else(|| "localhost".into());
                (
                    "Inspect a browser page in real time using PostGate Chobitsu CDP",
                    format!(
                        "Inspect live frontend state for `{pattern}`:\n\
                         1. Check `postgate.debug.status`; start it with `postgate.debug.start` if not running.\n\
                         2. Ensure a `debug://` rule matches `{pattern}` (check `postgate.rules.explain` / `postgate.rules.upsert_group`).\n\
                         3. List active sessions via `postgate.debug.sessions`.\n\
                         4. Read `postgate.debug.console_logs`, `postgate.debug.page_errors`, and `postgate.debug.network_requests`.\n\
                         5. Use `postgate.debug.eval_js` or `postgate.debug.cdp_send` to inspect DOM/application state live."
                    ),
                )
            }
            other => {
                return Err(ErrorData::invalid_params(
                    format!("Unknown PostGate prompt '{other}'"),
                    None,
                ));
            }
        };

        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, prompt_text)])
                .with_description(description)
                .into(),
        )
    }
}
