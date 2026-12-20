//! Unified `postgate-cli` binary for agents and developers.
//!
//! Connects automatically to a running PostGate desktop app via the local
//! owner-only (`0600`) `~/.postgate/session.json` discovery file (or explicit
//! `--endpoint`/`--token` / `POSTGATE_MCP_ENDPOINT`/`POSTGATE_MCP_TOKEN`), and
//! exposes both `postgate-cli mcp stdio` and direct JSON subcommands for every
//! PostGate domain.

use postgate_lib::mcp_bridge::{run_stdio_bridge, PostGateMcpClient};
use postgate_lib::mcp_discovery;
use serde_json::{json, Map, Value};
use std::io::Read;

struct GlobalOpts {
    endpoint: Option<String>,
    token: Option<String>,
    compact: bool,
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let (opts, args) = extract_global_opts(&raw_args)?;

    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return Ok(());
    }

    // Fast-path: `postgate-cli mcp stdio` bridges stdio directly without printing anything.
    if args.len() >= 2 && args[0] == "mcp" && args[1] == "stdio" {
        return run_stdio_bridge(
            "postgate-cli",
            opts.endpoint.as_deref(),
            opts.token.as_deref(),
        )
        .await;
    }

    // Fast-path: local session discovery info (works even before connecting).
    if args.len() >= 2 && args[0] == "mcp" && args[1] == "session" {
        let path = mcp_discovery::session_file_path();
        let desc = mcp_discovery::read_session_file();
        print_json(
            &json!({
                "sessionFile": path.map(|p| p.display().to_string()),
                "discovered": desc.as_ref().map(|d| json!({
                    "endpoint": d.endpoint,
                    "port": d.port,
                    "pid": d.pid,
                    "clientId": d.client_id,
                    "clientName": d.client_name,
                    "caCertPath": d.ca_cert_path,
                    "updatedAt": d.updated_at,
                })),
            }),
            opts.compact,
        );
        return Ok(());
    }

    let client = PostGateMcpClient::connect(
        "postgate-cli",
        opts.endpoint.as_deref(),
        opts.token.as_deref(),
    )
    .await?;

    let result = dispatch(&client, &args).await;
    client.close().await;
    let output = result?;
    print_json(&output, opts.compact);
    Ok(())
}

async fn dispatch(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let cmd = args[0].as_str();
    let rest = &args[1..];

    match cmd {
        "call" => {
            let tool = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli call <tool_name> [json_or_-]"))?;
            let payload = match rest.get(1).map(String::as_str) {
                None => json!({}),
                Some("-") => {
                    let mut buf = String::new();
                    std::io::stdin().read_to_string(&mut buf)?;
                    if buf.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&buf)?
                    }
                }
                Some(raw) => serde_json::from_str(raw)?,
            };
            client.call_tool_json(tool, payload).await
        }
        "resource" => {
            let uri = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli resource <postgate://...>"))?;
            let res = client.read_resource(uri).await?;
            Ok(serde_json::to_value(res)?)
        }
        "status" => {
            let proxy = client.call_tool_json("postgate.proxy.status", json!({})).await?;
            let debug = client.call_tool_json("postgate.debug.status", json!({})).await?;
            let cert = client.call_tool_json("postgate.cert.get", json!({})).await?;
            let caps = client
                .call_tool_json("postgate.system.capabilities", json!({}))
                .await?;
            Ok(json!({
                "endpoint": client.endpoint,
                "proxy": proxy,
                "debug": debug,
                "cert": {
                    "installed": cert.get("installed"),
                    "certPath": cert.get("certPath"),
                    "cacheEntries": cert.get("cacheEntries"),
                },
                "capabilities": caps,
            }))
        }
        "mcp" => dispatch_mcp(client, rest).await,
        "proxy" => dispatch_proxy(client, rest).await,
        "rules" => dispatch_rules(client, rest).await,
        "values" => dispatch_values(client, rest).await,
        "capture" => dispatch_capture(client, rest).await,
        "replay" => dispatch_replay(client, rest).await,
        "debug" => dispatch_debug(client, rest).await,
        "cert" => dispatch_cert(client, rest).await,
        "plugins" => dispatch_plugins(client, rest).await,
        "profile" => dispatch_profile(client, rest).await,
        "sync" => dispatch_sync(client, rest).await,
        "system" => dispatch_system(client, rest).await,
        other => anyhow::bail!("Unknown command '{other}'. Run `postgate-cli --help` for usage."),
    }
}

async fn dispatch_mcp(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "status" => client.call_tool_json("postgate.mcp.status", json!({})).await,
        "tools" => {
            let list = client.list_tools().await?;
            let compact: Vec<Value> = list
                .tools
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                    })
                })
                .collect();
            Ok(json!({ "count": compact.len(), "tools": compact }))
        }
        "resources" => {
            let resources = client.list_resources().await?;
            let templates = client.list_resource_templates().await?;
            Ok(json!({
                "resources": resources.resources,
                "templates": templates.resource_templates,
            }))
        }
        "prompts" => {
            let prompts = client.list_prompts().await?;
            Ok(serde_json::to_value(prompts.prompts)?)
        }
        "config" => {
            client
                .call_tool_json("postgate.mcp.client_config", json!({}))
                .await
        }
        "clients" => {
            client
                .call_tool_json("postgate.mcp.list_clients", json!({}))
                .await
        }
        "audit" => {
            let flags = parse_flags(rest);
            let limit = flags.get("limit").and_then(|v| v.parse::<i32>().ok());
            client
                .call_tool_json("postgate.mcp.audit_events", json!({ "limit": limit }))
                .await
        }
        other => anyhow::bail!("Unknown `mcp` subcommand '{other}'"),
    }
}

async fn dispatch_proxy(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "status" => client.call_tool_json("postgate.proxy.status", json!({})).await,
        "start" => {
            let flags = parse_flags(rest);
            let mut body = Map::new();
            if let Some(p) = flags.get("port").and_then(|v| v.parse::<u16>().ok()) {
                body.insert("port".into(), json!(p));
            }
            if let Some(dp) = flags.get("debug-port").and_then(|v| v.parse::<u16>().ok()) {
                body.insert("debugPort".into(), json!(dp));
            }
            if flags.contains_key("no-http2") {
                body.insert("enableHttp2".into(), json!(false));
            }
            if flags.contains_key("quic") {
                body.insert("enableQuic".into(), json!(true));
            }
            client
                .call_tool_json("postgate.proxy.start", Value::Object(body))
                .await
        }
        "stop" => client.call_tool_json("postgate.proxy.stop", json!({})).await,
        "ips" => {
            client
                .call_tool_json("postgate.proxy.get_local_ips", json!({}))
                .await
        }
        "clear-dns" => {
            client
                .call_tool_json("postgate.proxy.clear_dns_cache", json!({}))
                .await
        }
        "persistence" => match rest.first().map(String::as_str) {
            None => {
                client
                    .call_tool_json("postgate.proxy.get_persistence", json!({}))
                    .await
            }
            Some("on" | "true" | "1") => {
                client
                    .call_tool_json("postgate.proxy.set_persistence", json!({ "enabled": true }))
                    .await
            }
            Some("off" | "false" | "0") => {
                client
                    .call_tool_json("postgate.proxy.set_persistence", json!({ "enabled": false }))
                    .await
            }
            Some(other) => anyhow::bail!("Expected 'on' or 'off', got '{other}'"),
        },
        other => anyhow::bail!("Unknown `proxy` subcommand '{other}'"),
    }
}

async fn dispatch_rules(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "list" => {
            client
                .call_tool_json("postgate.rules.list_groups", json!({}))
                .await
        }
        "get" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let body = if let Some(name) = flags.get("name") {
                json!({ "name": name })
            } else if let Some(id) = flags
                .get("id")
                .map(String::as_str)
                .or_else(|| pos.first().copied())
            {
                json!({ "id": id })
            } else {
                anyhow::bail!("Usage: postgate-cli rules get <id> | --name <name>");
            };
            client.call_tool_json("postgate.rules.get_group", body).await
        }
        "validate" => {
            let content = read_text_arg_or_stdin(rest)?;
            client
                .call_tool_json("postgate.rules.validate", json!({ "content": content }))
                .await
        }
        "explain" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let url = flags
                .get("url")
                .map(String::as_str)
                .or_else(|| pos.first().copied())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Usage: postgate-cli rules explain <url> [--method GET] [--candidate <rules>]"
                    )
                })?;
            let mut body = Map::new();
            body.insert("url".into(), json!(url));
            if let Some(m) = flags.get("method") {
                body.insert("method".into(), json!(m));
            }
            if let Some(c) = flags.get("candidate") {
                body.insert("candidateRules".into(), json!(c));
            }
            client
                .call_tool_json("postgate.rules.explain", Value::Object(body))
                .await
        }
        "upsert" => {
            let flags = parse_flags(rest);
            let name = flags
                .get("name")
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Usage: postgate-cli rules upsert --name <name> [--id <id>] [--file <path> | --content <text>] [--disabled]"
                    )
                })?;
            let raw_content = if let Some(file) = flags.get("file") {
                std::fs::read_to_string(file)?
            } else if let Some(content) = flags.get("content") {
                content.clone()
            } else {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf
            };
            let mut body = Map::new();
            body.insert("name".into(), json!(name));
            body.insert("rawContent".into(), json!(raw_content));
            if let Some(id) = flags.get("id") {
                body.insert("id".into(), json!(id));
            }
            if let Some(folder) = flags.get("folder") {
                body.insert("folder".into(), json!(folder));
            }
            if flags.contains_key("disabled") {
                body.insert("enabled".into(), json!(false));
            }
            client
                .call_tool_json("postgate.rules.upsert_group", Value::Object(body))
                .await
        }
        "append" => {
            let pos = positional_args(rest);
            if pos.len() < 2 {
                anyhow::bail!("Usage: postgate-cli rules append <group_id> <line1> [line2...]");
            }
            let lines: Vec<String> = pos[1..].iter().map(|s| (*s).to_string()).collect();
            client
                .call_tool_json(
                    "postgate.rules.append_lines",
                    json!({ "id": pos[0], "lines": lines }),
                )
                .await
        }
        "remove" => {
            let pos = positional_args(rest);
            if pos.len() < 2 {
                anyhow::bail!("Usage: postgate-cli rules remove <group_id> <line1> [line2...]");
            }
            let lines: Vec<String> = pos[1..].iter().map(|s| (*s).to_string()).collect();
            client
                .call_tool_json(
                    "postgate.rules.remove_lines",
                    json!({ "id": pos[0], "lines": lines }),
                )
                .await
        }
        "toggle" => {
            let pos = positional_args(rest);
            if pos.len() < 2 {
                anyhow::bail!("Usage: postgate-cli rules toggle <group_id> <on|off>");
            }
            let enabled = matches!(pos[1], "on" | "true" | "1");
            client
                .call_tool_json(
                    "postgate.rules.toggle_group",
                    json!({ "id": pos[0], "enabled": enabled }),
                )
                .await
        }
        "delete" => {
            let id = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli rules delete <group_id>"))?;
            client
                .call_tool_json("postgate.rules.delete_group", json!({ "id": id }))
                .await
        }
        "import-whistle" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let path = pos
                .first()
                .copied()
                .or_else(|| flags.get("path").map(String::as_str))
                .ok_or_else(|| {
                    anyhow::anyhow!("Usage: postgate-cli rules import-whistle <file> [--name <group>]")
                })?;
            client
                .call_tool_json(
                    "postgate.rules.import_whistle",
                    json!({ "path": path, "groupName": flags.get("name") }),
                )
                .await
        }
        other => anyhow::bail!("Unknown `rules` subcommand '{other}'"),
    }
}

async fn dispatch_values(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "list" => client.call_tool_json("postgate.values.list", json!({})).await,
        "get" => {
            let name = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli values get <name>"))?;
            client
                .call_tool_json("postgate.values.get", json!({ "name": name }))
                .await
        }
        "save" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let name = pos
                .first()
                .copied()
                .ok_or_else(|| {
                    anyhow::anyhow!("Usage: postgate-cli values save <name> [<content> | --file <path>]")
                })?;
            let content = if let Some(file) = flags.get("file") {
                std::fs::read_to_string(file)?
            } else if let Some(inline) = pos.get(1) {
                (*inline).to_string()
            } else {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf
            };
            client
                .call_tool_json(
                    "postgate.values.save",
                    json!({ "name": name, "content": content }),
                )
                .await
        }
        "rename" => {
            if rest.len() < 2 {
                anyhow::bail!("Usage: postgate-cli values rename <old_name> <new_name>");
            }
            client
                .call_tool_json(
                    "postgate.values.rename",
                    json!({ "oldName": rest[0], "newName": rest[1] }),
                )
                .await
        }
        "delete" => {
            let name = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli values delete <name>"))?;
            client
                .call_tool_json("postgate.values.delete", json!({ "name": name }))
                .await
        }
        other => anyhow::bail!("Unknown `values` subcommand '{other}'"),
    }
}

async fn dispatch_capture(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("search");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "search" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let mut body = Map::new();
            if let Some(q) = flags
                .get("search")
                .map(String::as_str)
                .or_else(|| pos.first().copied())
            {
                body.insert("search".into(), json!(q));
            }
            if let Some(m) = flags.get("method") {
                body.insert("methods".into(), json!(split_csv(m)));
            }
            if let Some(h) = flags.get("host") {
                body.insert("hosts".into(), json!(split_csv(h)));
            }
            if let Some(s) = flags.get("status") {
                let codes: Vec<u16> = split_csv(s)
                    .iter()
                    .filter_map(|x| x.parse::<u16>().ok())
                    .collect();
                body.insert("statusCodes".into(), json!(codes));
            }
            if let Some(l) = flags.get("limit").and_then(|v| v.parse::<usize>().ok()) {
                body.insert("limit".into(), json!(l));
            }
            if flags.contains_key("unredacted") {
                body.insert("redact".into(), json!(false));
            }
            client
                .call_tool_json("postgate.capture.search", Value::Object(body))
                .await
        }
        "get" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let id = pos
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli capture get <id> [--unredacted]"))?;
            client
                .call_tool_json(
                    "postgate.capture.get",
                    json!({ "id": id, "redact": !flags.contains_key("unredacted") }),
                )
                .await
        }
        "wait" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let mut body = Map::new();
            if let Some(q) = flags
                .get("search")
                .map(String::as_str)
                .or_else(|| pos.first().copied())
            {
                body.insert("search".into(), json!(q));
            }
            if let Some(h) = flags.get("host") {
                body.insert("hosts".into(), json!(split_csv(h)));
            }
            if let Some(m) = flags.get("method") {
                body.insert("methods".into(), json!(split_csv(m)));
            }
            if let Some(t) = flags.get("timeout").and_then(|v| v.parse::<u64>().ok()) {
                body.insert("timeoutMs".into(), json!(t));
            }
            if let Some(since) = flags.get("since").and_then(|v| v.parse::<i64>().ok()) {
                body.insert("since".into(), json!(since));
            }
            if flags.contains_key("unredacted") {
                body.insert("redact".into(), json!(false));
            }
            client
                .call_tool_json("postgate.capture.wait", Value::Object(body))
                .await
        }
        "body" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let id = pos
                .first()
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Usage: postgate-cli capture body <id> [response|request] [--encoding auto|utf8|base64]"
                    )
                })?;
            let side = pos
                .get(1)
                .copied()
                .or_else(|| flags.get("side").map(String::as_str))
                .unwrap_or("response");
            client
                .call_tool_json(
                    "postgate.capture.get_body",
                    json!({
                        "id": id,
                        "side": side,
                        "encoding": flags.get("encoding"),
                        "source": flags.get("source"),
                        "redact": !flags.contains_key("unredacted"),
                    }),
                )
                .await
        }
        "diff" => {
            let pos = positional_args(rest);
            if pos.len() < 2 {
                anyhow::bail!("Usage: postgate-cli capture diff <left_id> <right_id>");
            }
            client
                .call_tool_json(
                    "postgate.capture.diff",
                    json!({ "leftId": pos[0], "rightId": pos[1] }),
                )
                .await
        }
        "curl" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let id = pos
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli capture curl <id> [--unredacted]"))?;
            client
                .call_tool_json(
                    "postgate.capture.to_curl",
                    json!({ "id": id, "redact": !flags.contains_key("unredacted") }),
                )
                .await
        }
        "har" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let ids = if pos.is_empty() {
                None
            } else {
                Some(pos.iter().map(|s| (*s).to_string()).collect::<Vec<_>>())
            };
            client
                .call_tool_json(
                    "postgate.capture.export_har",
                    json!({
                        "ids": ids,
                        "includeBodies": !flags.contains_key("no-bodies"),
                        "redact": !flags.contains_key("unredacted"),
                    }),
                )
                .await
        }
        "count" => {
            client
                .call_tool_json("postgate.capture.history_count", json!({}))
                .await
        }
        "clear" => {
            let flags = parse_flags(rest);
            if flags.contains_key("memory-only") {
                client
                    .call_tool_json("postgate.capture.clear_memory", json!({}))
                    .await
            } else if let Some(before) = flags.get("before").and_then(|v| v.parse::<i64>().ok()) {
                client
                    .call_tool_json(
                        "postgate.capture.clear_history_before",
                        json!({ "beforeTimestamp": before }),
                    )
                    .await
            } else {
                client
                    .call_tool_json("postgate.capture.clear_history", json!({}))
                    .await
            }
        }
        "streams" => {
            let flags = parse_flags(rest);
            let limit = flags.get("limit").and_then(|v| v.parse::<usize>().ok());
            client
                .call_tool_json("postgate.capture.list_streams", json!({ "limit": limit }))
                .await
        }
        "stream-messages" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let cid = pos
                .first()
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Usage: postgate-cli capture stream-messages <connection_id> [--offset N] [--limit N]"
                    )
                })?;
            client
                .call_tool_json(
                    "postgate.capture.get_stream_messages",
                    json!({
                        "connectionId": cid,
                        "offset": flags.get("offset").and_then(|v| v.parse::<usize>().ok()),
                        "limit": flags.get("limit").and_then(|v| v.parse::<usize>().ok()),
                    }),
                )
                .await
        }
        "wait-stream" => {
            let flags = parse_flags(rest);
            client
                .call_tool_json(
                    "postgate.capture.wait_stream_message",
                    json!({
                        "connectionId": flags.get("connection"),
                        "contains": flags.get("contains"),
                        "timeoutMs": flags.get("timeout").and_then(|v| v.parse::<u64>().ok()),
                    }),
                )
                .await
        }
        other => anyhow::bail!("Unknown `capture` subcommand '{other}'"),
    }
}

async fn dispatch_replay(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("tree");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "tree" => {
            client
                .call_tool_json("postgate.replay.get_tree", json!({}))
                .await
        }
        "collections" => {
            client
                .call_tool_json("postgate.replay.list_collections", json!({}))
                .await
        }
        "requests" => {
            let flags = parse_flags(rest);
            client
                .call_tool_json(
                    "postgate.replay.list_requests",
                    json!({ "collectionId": flags.get("collection") }),
                )
                .await
        }
        "get" => {
            let id = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli replay get <id>"))?;
            client
                .call_tool_json("postgate.replay.get_request", json!({ "id": id }))
                .await
        }
        "delete" => {
            let id = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli replay delete <id>"))?;
            client
                .call_tool_json("postgate.replay.delete_request", json!({ "id": id }))
                .await
        }
        "exec" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let mut body = Map::new();
            if flags.contains_key("through-proxy") {
                body.insert("throughProxy".into(), json!(true));
            }
            if let Some(saved_id) = flags.get("id") {
                body.insert("savedRequestId".into(), json!(saved_id));
            } else {
                let url = flags
                    .get("url")
                    .map(String::as_str)
                    .or_else(|| pos.first().copied())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Usage: postgate-cli replay exec (<url> | --id <saved_id>) [--method POST] [--body <text>] [--through-proxy]"
                        )
                    })?;
                body.insert("url".into(), json!(url));
                if let Some(m) = flags.get("method") {
                    body.insert("method".into(), json!(m));
                }
                if let Some(b) = flags.get("body") {
                    body.insert("body".into(), json!(b));
                }
                if let Some(ct) = flags.get("content-type") {
                    body.insert("contentType".into(), json!(ct));
                }
            }
            client
                .call_tool_json("postgate.replay.execute", Value::Object(body))
                .await
        }
        "import" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            let id = pos
                .first()
                .ok_or_else(|| {
                    anyhow::anyhow!("Usage: postgate-cli replay import <capture_id> [--collection <id>]")
                })?;
            client
                .call_tool_json(
                    "postgate.replay.import_capture",
                    json!({ "id": id, "collectionId": flags.get("collection") }),
                )
                .await
        }
        "history" => {
            let flags = parse_flags(rest);
            client
                .call_tool_json(
                    "postgate.replay.history",
                    json!({ "limit": flags.get("limit").and_then(|v| v.parse::<i32>().ok()) }),
                )
                .await
        }
        "clear-history" => {
            client
                .call_tool_json("postgate.replay.clear_history", json!({}))
                .await
        }
        other => anyhow::bail!("Unknown `replay` subcommand '{other}'"),
    }
}

async fn dispatch_debug(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "status" => client.call_tool_json("postgate.debug.status", json!({})).await,
        "start" => {
            let flags = parse_flags(rest);
            client
                .call_tool_json(
                    "postgate.debug.start",
                    json!({ "port": flags.get("port").and_then(|v| v.parse::<u16>().ok()) }),
                )
                .await
        }
        "stop" => client.call_tool_json("postgate.debug.stop", json!({})).await,
        "sessions" => {
            client
                .call_tool_json("postgate.debug.sessions", json!({}))
                .await
        }
        "console" => {
            let flags = parse_flags(rest);
            let pos = positional_args(rest);
            client
                .call_tool_json(
                    "postgate.debug.console_logs",
                    json!({
                        "sessionId": pos.first().copied().or_else(|| flags.get("session").map(String::as_str)),
                        "limit": flags.get("limit").and_then(|v| v.parse::<usize>().ok()),
                    }),
                )
                .await
        }
        "errors" => {
            let sid = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli debug errors <session_id>"))?;
            client
                .call_tool_json("postgate.debug.page_errors", json!({ "sessionId": sid }))
                .await
        }
        "network" => {
            let sid = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli debug network <session_id>"))?;
            client
                .call_tool_json(
                    "postgate.debug.network_requests",
                    json!({ "sessionId": sid }),
                )
                .await
        }
        "eval" => {
            let pos = positional_args(rest);
            if pos.len() < 2 {
                anyhow::bail!("Usage: postgate-cli debug eval <session_id> <js_expression>");
            }
            client
                .call_tool_json(
                    "postgate.debug.eval_js",
                    json!({ "sessionId": pos[0], "expression": pos[1] }),
                )
                .await
        }
        "cdp" => {
            let pos = positional_args(rest);
            if pos.len() < 2 {
                anyhow::bail!("Usage: postgate-cli debug cdp <session_id> <method> [json_params]");
            }
            let params = match pos.get(2) {
                Some(raw) => serde_json::from_str(raw)?,
                None => json!({}),
            };
            client
                .call_tool_json(
                    "postgate.debug.cdp_send",
                    json!({ "sessionId": pos[0], "method": pos[1], "params": params }),
                )
                .await
        }
        "clear" => {
            client
                .call_tool_json("postgate.debug.clear_all", json!({}))
                .await
        }
        other => anyhow::bail!("Unknown `debug` subcommand '{other}'"),
    }
}

async fn dispatch_cert(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("get");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "get" => client.call_tool_json("postgate.cert.get", json!({})).await,
        "install" => client.call_tool_json("postgate.cert.install", json!({})).await,
        "export" => {
            let path = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli cert export <path>"))?;
            client
                .call_tool_json("postgate.cert.export", json!({ "path": path }))
                .await
        }
        "clear-cache" => {
            client
                .call_tool_json("postgate.cert.clear_cache", json!({}))
                .await
        }
        other => anyhow::bail!("Unknown `cert` subcommand '{other}'"),
    }
}

async fn dispatch_plugins(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "list" => client.call_tool_json("postgate.plugins.list", json!({})).await,
        "discover" => {
            client
                .call_tool_json("postgate.plugins.discover", json!({}))
                .await
        }
        "get" => {
            let id = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli plugins get <plugin_id>"))?;
            client
                .call_tool_json("postgate.plugins.get", json!({ "pluginId": id }))
                .await
        }
        "load" => {
            let id = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli plugins load <plugin_id>"))?;
            client
                .call_tool_json("postgate.plugins.load", json!({ "pluginId": id }))
                .await
        }
        "unload" => {
            let id = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli plugins unload <plugin_id>"))?;
            client
                .call_tool_json("postgate.plugins.unload", json!({ "pluginId": id }))
                .await
        }
        "reload" => {
            let id = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli plugins reload <plugin_id>"))?;
            client
                .call_tool_json("postgate.plugins.reload", json!({ "pluginId": id }))
                .await
        }
        "toggle" => {
            if rest.len() < 2 {
                anyhow::bail!("Usage: postgate-cli plugins toggle <plugin_id> <on|off>");
            }
            let enabled = matches!(rest[1].as_str(), "on" | "true" | "1");
            client
                .call_tool_json(
                    "postgate.plugins.toggle",
                    json!({ "pluginId": rest[0], "enabled": enabled }),
                )
                .await
        }
        "panels" => {
            client
                .call_tool_json("postgate.plugins.panels", json!({}))
                .await
        }
        "dir" => {
            client
                .call_tool_json("postgate.plugins.get_dir", json!({}))
                .await
        }
        "install-npm" => {
            let pkg = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli plugins install-npm <pkg>"))?;
            client
                .call_tool_json(
                    "postgate.plugins.install_npm",
                    json!({ "packageName": pkg }),
                )
                .await
        }
        "install-path" => {
            let path = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli plugins install-path <path>"))?;
            client
                .call_tool_json(
                    "postgate.plugins.install_path",
                    json!({ "sourcePath": path }),
                )
                .await
        }
        "uninstall" => {
            let id = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli plugins uninstall <plugin_id>"))?;
            client
                .call_tool_json("postgate.plugins.uninstall", json!({ "pluginId": id }))
                .await
        }
        other => anyhow::bail!("Unknown `plugins` subcommand '{other}'"),
    }
}

async fn dispatch_profile(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("inspect");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "inspect" => {
            let path = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli profile inspect <path>"))?;
            client
                .call_tool_json("postgate.profile.inspect", json!({ "path": path }))
                .await
        }
        "export" => {
            let path = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli profile export <path>"))?;
            client
                .call_tool_json("postgate.profile.export", json!({ "path": path }))
                .await
        }
        "import" => {
            let path = rest
                .first()
                .ok_or_else(|| anyhow::anyhow!("Usage: postgate-cli profile import <path>"))?;
            client
                .call_tool_json("postgate.profile.import", json!({ "path": path }))
                .await
        }
        other => anyhow::bail!("Unknown `profile` subcommand '{other}'"),
    }
}

async fn dispatch_sync(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    match sub {
        "status" => client.call_tool_json("postgate.sync.status", json!({})).await,
        "push" => client.call_tool_json("postgate.sync.push", json!({})).await,
        "pull" => client.call_tool_json("postgate.sync.pull", json!({})).await,
        other => anyhow::bail!("Unknown `sync` subcommand '{other}'"),
    }
}

async fn dispatch_system(client: &PostGateMcpClient, args: &[String]) -> anyhow::Result<Value> {
    let sub = args.first().map(String::as_str).unwrap_or("capabilities");
    match sub {
        "capabilities" => {
            client
                .call_tool_json("postgate.system.capabilities", json!({}))
                .await
        }
        "show-window" => {
            client
                .call_tool_json("postgate.system.show_window", json!({}))
                .await
        }
        other => anyhow::bail!("Unknown `system` subcommand '{other}'"),
    }
}

fn extract_global_opts(raw: &[String]) -> anyhow::Result<(GlobalOpts, Vec<String>)> {
    let mut opts = GlobalOpts {
        endpoint: None,
        token: None,
        compact: false,
    };
    let mut rest = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--endpoint" => {
                let val = raw
                    .get(i + 1)
                    .ok_or_else(|| anyhow::anyhow!("--endpoint requires a value"))?;
                opts.endpoint = Some(val.clone());
                i += 2;
            }
            "--token" => {
                let val = raw
                    .get(i + 1)
                    .ok_or_else(|| anyhow::anyhow!("--token requires a value"))?;
                opts.token = Some(val.clone());
                i += 2;
            }
            "--compact" | "--raw" => {
                opts.compact = true;
                i += 1;
            }
            _ => {
                rest.push(raw[i].clone());
                i += 1;
            }
        }
    }
    Ok((opts, rest))
}

fn parse_flags(args: &[String]) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(stripped) = args[i].strip_prefix("--") {
            if let Some((k, v)) = stripped.split_once('=') {
                map.insert(k.to_string(), v.to_string());
                i += 1;
            } else if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                map.insert(stripped.to_string(), args[i + 1].clone());
                i += 2;
            } else {
                map.insert(stripped.to_string(), "true".to_string());
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    map
}

fn positional_args(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(stripped) = args[i].strip_prefix("--") {
            if stripped.contains('=') {
                i += 1;
            } else if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            out.push(args[i].as_str());
            i += 1;
        }
    }
    out
}

fn read_text_arg_or_stdin(args: &[String]) -> anyhow::Result<String> {
    if let Some(first) = args.first() {
        if first == "-" {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            return Ok(buf);
        }
        return Ok(first.clone());
    }
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf)?;
    Ok(buf)
}

fn split_csv(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

fn print_json(value: &Value, compact: bool) {
    let rendered = if compact {
        serde_json::to_string(value)
    } else {
        serde_json::to_string_pretty(value)
    };
    match rendered {
        Ok(s) => println!("{s}"),
        Err(_) => println!("{value}"),
    }
}

fn print_usage() {
    println!(
        "PostGate CLI — Zero-friction agent & developer control over PostGate\n\n\
         USAGE:\n  \
           postgate-cli [--endpoint <url>] [--token <token>] [--compact] <command> [args...]\n\n\
         DISCOVERY:\n  \
           Automatically reads ~/.postgate/session.json (0600) published by the running\n  \
           PostGate app when --token / POSTGATE_MCP_TOKEN is omitted.\n\n\
         COMMANDS:\n  \
           status                          Combined proxy, debug, cert, and runtime summary\n  \
           call <tool_name> [json|-]       Invoke any PostGate MCP tool directly\n  \
           resource <postgate://...>       Read any PostGate MCP resource URI\n  \
           mcp stdio|status|session|tools|resources|prompts|config|clients|audit\n  \
           proxy status|start|stop|ips|clear-dns|persistence [on|off]\n  \
           rules list|get|validate|explain|upsert|append|remove|toggle|delete|import-whistle\n  \
           values list|get|save|rename|delete\n  \
           capture search|get|wait|body|diff|curl|har|count|clear|streams|stream-messages|wait-stream\n  \
           replay tree|collections|requests|get|delete|exec|import|history|clear-history\n  \
           debug status|start|stop|sessions|console|errors|network|eval|cdp|clear\n  \
           cert get|install|export|clear-cache\n  \
           plugins list|discover|get|load|unload|reload|toggle|panels|dir|install-npm|install-path|uninstall\n  \
           profile inspect|export|import\n  \
           sync status|push|pull\n  \
           system capabilities|show-window"
    );
}
