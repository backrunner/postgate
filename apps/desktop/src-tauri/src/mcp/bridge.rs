//! Shared MCP client & stdio bridge helpers used by both `postgate-cli` and
//! `postgate-mcp-stdio`. Automatically discovers `~/.postgate/session.json`
//! when explicit flags/env vars are not provided.

use crate::mcp::discovery::resolve_mcp_connection;
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ClientConfig,
        ContentBlock, GetPromptRequestParams, GetPromptResponse, GetPromptResult, Implementation,
        JsonObject, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
        ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse,
        ReadResourceResult, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RunningService},
    transport::{
        io::stdio, streamable_http_client::StreamableHttpClientTransportConfig,
        StreamableHttpClientTransport,
    },
    ErrorData, RoleClient, RoleServer, ServerHandler, ServiceError, ServiceExt,
};

#[derive(Clone)]
struct StdioBridge {
    peer: rmcp::Peer<RoleClient>,
    name: &'static str,
}

impl ServerHandler for StdioBridge {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new(self.name, env!("CARGO_PKG_VERSION")))
        .with_instructions(
            "Bridge stdio MCP requests to the local PostGate desktop MCP server (auto-discovered via ~/.postgate/session.json).",
        )
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.peer.list_tools(request).await.map_err(to_error_data)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.peer
            .call_tool(request)
            .await
            .map(Into::into)
            .map_err(to_error_data)
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        self.peer
            .list_resources(request)
            .await
            .map_err(to_error_data)
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        self.peer
            .list_resource_templates(request)
            .await
            .map_err(to_error_data)
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        self.peer
            .read_resource(request)
            .await
            .map(Into::into)
            .map_err(to_error_data)
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        self.peer.list_prompts(request).await.map_err(to_error_data)
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        self.peer
            .get_prompt(request)
            .await
            .map(Into::into)
            .map_err(to_error_data)
    }
}

fn to_error_data(error: ServiceError) -> ErrorData {
    match error {
        ServiceError::McpError(err) => err,
        other => ErrorData::internal_error(other.to_string(), None),
    }
}

/// High-level client connected to a running PostGate MCP server.
pub struct PostGateMcpClient {
    running: RunningService<RoleClient, ClientConfig>,
    pub endpoint: String,
}

impl PostGateMcpClient {
    pub async fn connect(
        client_name: &str,
        cli_endpoint: Option<&str>,
        cli_token: Option<&str>,
    ) -> anyhow::Result<Self> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let (endpoint, token) =
            resolve_mcp_connection(cli_endpoint, cli_token).map_err(anyhow::Error::msg)?;
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(endpoint.clone()).auth_header(token),
        );
        let running = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new(client_name.to_string(), env!("CARGO_PKG_VERSION")),
        )
        .serve(transport)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "Failed to connect to PostGate MCP server at {}: {}",
                endpoint,
                e
            )
        })?;
        Ok(Self { running, endpoint })
    }

    pub fn peer(&self) -> &rmcp::Peer<RoleClient> {
        self.running.peer()
    }

    pub async fn list_tools(&self) -> anyhow::Result<ListToolsResult> {
        Ok(self.running.peer().list_tools(None).await?)
    }

    pub async fn list_resources(&self) -> anyhow::Result<ListResourcesResult> {
        Ok(self.running.peer().list_resources(None).await?)
    }

    pub async fn list_resource_templates(&self) -> anyhow::Result<ListResourceTemplatesResult> {
        Ok(self.running.peer().list_resource_templates(None).await?)
    }

    pub async fn read_resource(&self, uri: &str) -> anyhow::Result<ReadResourceResult> {
        Ok(self
            .running
            .peer()
            .read_resource(ReadResourceRequestParams::new(uri.to_string()))
            .await?)
    }

    pub async fn list_prompts(&self) -> anyhow::Result<ListPromptsResult> {
        Ok(self.running.peer().list_prompts(None).await?)
    }

    pub async fn get_prompt(
        &self,
        name: &str,
        arguments: Option<JsonObject>,
    ) -> anyhow::Result<GetPromptResult> {
        let mut params = GetPromptRequestParams::new(name.to_string());
        if let Some(args) = arguments {
            params = params.with_arguments(args);
        }
        Ok(self.running.peer().get_prompt(params).await?)
    }

    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Option<JsonObject>,
    ) -> anyhow::Result<CallToolResult> {
        let mut params = CallToolRequestParams::new(name.to_string());
        if let Some(args) = arguments {
            params = params.with_arguments(args);
        }
        Ok(self.running.peer().call_tool(params).await?)
    }

    /// Invoke a tool and return its decoded JSON value (or raw text string).
    pub async fn call_tool_json(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let map = match arguments {
            serde_json::Value::Null => None,
            serde_json::Value::Object(obj) => Some(obj),
            other => {
                anyhow::bail!("Tool arguments must be a JSON object, got: {}", other);
            }
        };
        let result = self.call_tool(name, map).await?;
        let text = extract_tool_text(&result);
        if result.is_error.unwrap_or(false) {
            anyhow::bail!("{}", text);
        }
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) {
            Ok(parsed)
        } else {
            Ok(serde_json::Value::String(text))
        }
    }

    pub async fn close(self) {
        let _ = self.running.cancel().await;
    }
}

pub fn extract_tool_text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Serve a full-capability MCP stdio bridge connected to PostGate's local
/// Streamable HTTP MCP server.
pub async fn run_stdio_bridge(
    server_name: &'static str,
    cli_endpoint: Option<&str>,
    cli_token: Option<&str>,
) -> anyhow::Result<()> {
    let client = PostGateMcpClient::connect(server_name, cli_endpoint, cli_token).await?;
    let bridge = StdioBridge {
        peer: client.peer().clone(),
        name: server_name,
    };
    let stdio_server = bridge.serve(stdio()).await?;
    stdio_server.waiting().await?;
    client.close().await;
    Ok(())
}
