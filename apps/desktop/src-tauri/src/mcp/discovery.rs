//! Zero-friction local agent discovery (`0600` session file).
//!
//! When PostGate's local MCP server is running, it writes an owner-only
//! (`0600` on Unix) session descriptor to `~/.postgate/session.json` (override
//! via `POSTGATE_SESSION_FILE`). Local agents, `postgate` CLI, and
//! `postgate-mcp-stdio` read this file automatically so users never need to
//! manually copy-paste tokens, while keeping full bearer auth, scope
//! enforcement, audit logging, and one-click revocation/rotation in Settings.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

pub const SESSION_FILE_ENV: &str = "POSTGATE_SESSION_FILE";
pub const AUTO_DISCOVERY_CLIENT_NAME: &str = "Local Agent (Auto-Discovery)";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSessionDescriptor {
    pub version: u16,
    pub pid: u32,
    pub endpoint: String,
    pub port: u16,
    pub client_id: String,
    pub client_name: String,
    pub token: String,
    #[serde(default)]
    pub ca_cert_path: Option<String>,
    pub updated_at: i64,
}

/// Canonical path to the local discovery session file (`~/.postgate/session.json`).
pub fn session_file_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var(SESSION_FILE_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    dirs::home_dir().map(|home| home.join(".postgate").join("session.json"))
}

/// Atomically write the local session file with `0700` dir / `0600` file permissions on Unix.
pub fn write_session_file(desc: &LocalSessionDescriptor) -> io::Result<PathBuf> {
    let path = session_file_path().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Unable to determine home directory for ~/.postgate/session.json",
        )
    })?;
    write_session_file_at(&path, desc)?;
    Ok(path)
}

pub fn write_session_file_at(path: &Path, desc: &LocalSessionDescriptor) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }

    let bytes = serde_json::to_vec_pretty(desc)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = tempfile::Builder::new()
        .prefix(".session-")
        .tempfile_in(parent)?;
    std::fs::write(tmp.path(), &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600))?;
    }
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Read the local session descriptor if present and valid JSON.
pub fn read_session_file() -> Option<LocalSessionDescriptor> {
    let path = session_file_path()?;
    read_session_file_at(&path)
}

pub fn read_session_file_at(path: &Path) -> Option<LocalSessionDescriptor> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Remove the session file if owned by the current process (or unconditionally when `force` is true).
pub fn remove_session_file(force: bool) {
    let Some(path) = session_file_path() else {
        return;
    };
    if !path.exists() {
        return;
    }
    if !force {
        if let Some(existing) = read_session_file_at(&path) {
            if existing.pid != std::process::id() {
                return;
            }
        }
    }
    let _ = std::fs::remove_file(path);
}

/// Resolve `(endpoint, token)` in priority order:
/// 1. Explicit CLI arguments (`cli_endpoint` / `cli_token`)
/// 2. Environment variables (`POSTGATE_MCP_ENDPOINT` / `POSTGATE_MCP_TOKEN`)
/// 3. Local `0600` auto-discovery session file (`~/.postgate/session.json`)
pub fn resolve_mcp_connection(
    cli_endpoint: Option<&str>,
    cli_token: Option<&str>,
) -> std::result::Result<(String, String), String> {
    let env_endpoint = std::env::var("POSTGATE_MCP_ENDPOINT")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let env_token = std::env::var("POSTGATE_MCP_TOKEN")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let discovered = read_session_file();

    let endpoint = cli_endpoint
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or(env_endpoint)
        .or_else(|| discovered.as_ref().map(|d| d.endpoint.clone()))
        .unwrap_or_else(|| format!("http://127.0.0.1:{}/mcp", super::DEFAULT_MCP_PORT));

    let token = cli_token
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or(env_token)
        .or_else(|| discovered.as_ref().map(|d| d.token.clone()))
        .ok_or_else(|| {
            let path_hint = session_file_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "~/.postgate/session.json".to_string());
            format!(
                "No PostGate MCP token found. Launch PostGate (with Agent Control enabled) so it publishes {path_hint}, or set POSTGATE_MCP_TOKEN. If the \"{AUTO_DISCOVERY_CLIENT_NAME}\" client was revoked in Settings, create a client with that name to turn auto-discovery on again."
            )
        })?;

    Ok((endpoint, token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_session_file_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let desc = LocalSessionDescriptor {
            version: 1,
            pid: 42,
            endpoint: "http://127.0.0.1:18999/mcp".into(),
            port: 18999,
            client_id: "c1".into(),
            client_name: AUTO_DISCOVERY_CLIENT_NAME.into(),
            token: "pgmcp_testtoken".into(),
            ca_cert_path: Some("/tmp/ca.crt".into()),
            updated_at: 12345,
        };
        write_session_file_at(&path, &desc).unwrap();
        let loaded = read_session_file_at(&path).unwrap();
        assert_eq!(loaded.token, "pgmcp_testtoken");
        assert_eq!(loaded.port, 18999);
        assert_eq!(loaded.ca_cert_path.as_deref(), Some("/tmp/ca.crt"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
