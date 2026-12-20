//! Stdio MCP bridge binary for PostGate.
//! Automatically discovers `~/.postgate/session.json` when `POSTGATE_MCP_TOKEN`
//! is not explicitly set.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut endpoint: Option<String> = None;
    let mut token: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--endpoint" => endpoint = args.next(),
            "--token" => token = args.next(),
            "-h" | "--help" => {
                eprintln!(
                    "Usage: postgate-mcp-stdio [--endpoint <url>] [--token <token>]\n\n\
                     Bridges stdio MCP clients to PostGate's local Streamable HTTP MCP server.\n\
                     Automatically discovers ~/.postgate/session.json when --token / POSTGATE_MCP_TOKEN is omitted."
                );
                return Ok(());
            }
            _ => {}
        }
    }

    postgate_lib::mcp_bridge::run_stdio_bridge(
        "postgate-mcp-stdio",
        endpoint.as_deref(),
        token.as_deref(),
    )
    .await
}
