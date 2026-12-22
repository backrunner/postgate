//! Locate the user's `npm` even when the app was launched from a GUI.
//!
//! Finder/Dock/desktop launchers start apps with a minimal `PATH` that contains
//! neither Homebrew nor any Node version manager. `npm` is itself a
//! `#!/usr/bin/env node` script, so the child process needs a usable `PATH` too,
//! not just an absolute path to `npm`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

#[cfg(windows)]
const NPM_BINARIES: &[&str] = &["npm.cmd", "npm.exe"];
#[cfg(not(windows))]
const NPM_BINARIES: &[&str] = &["npm"];

/// Build a command for `npm`, with a `PATH` under which it can find `node`.
/// Returns `None` when npm cannot be located.
pub(crate) async fn npm_command() -> Option<tokio::process::Command> {
    let inherited: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();

    if let Some(npm) = find_npm(&inherited) {
        return Some(build_command(&npm, &inherited));
    }

    let mut dirs = login_shell_path().await;
    dirs.extend(inherited);
    dirs.extend(common_node_dirs());
    find_npm(&dirs).map(|npm| build_command(&npm, &dirs))
}

fn build_command(npm: &Path, dirs: &[PathBuf]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(npm);
    // Put npm's own directory first so it runs with the matching node binary.
    let search = npm.parent().map(Path::to_path_buf).into_iter();
    if let Ok(path) = std::env::join_paths(search.chain(dirs.iter().cloned())) {
        command.env("PATH", path);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn find_npm(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| NPM_BINARIES.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

/// Ask the user's interactive login shell for its `PATH`, which is where nvm,
/// fnm, asdf, Homebrew, ... register themselves.
#[cfg(unix)]
async fn login_shell_path() -> Vec<PathBuf> {
    const MARKER: &str = "__POSTGATE_PATH__";
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| OsString::from(if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/sh" }));

    let output = tokio::process::Command::new(shell)
        .args(["-i", "-l", "-c", &format!("echo {MARKER}; printenv PATH")])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(std::time::Duration::from_secs(5), output).await {
        Ok(Ok(output)) => parse_shell_path(&String::from_utf8_lossy(&output.stdout), MARKER),
        Ok(Err(error)) => {
            tracing::warn!("Failed to read PATH from the login shell: {}", error);
            Vec::new()
        }
        Err(_) => {
            tracing::warn!("Timed out reading PATH from the login shell");
            Vec::new()
        }
    }
}

#[cfg(not(unix))]
async fn login_shell_path() -> Vec<PathBuf> {
    Vec::new()
}

/// Shell startup files may print banners, so only trust the line after `marker`.
#[cfg(any(unix, test))]
fn parse_shell_path(stdout: &str, marker: &str) -> Vec<PathBuf> {
    stdout
        .lines()
        .skip_while(|line| line.trim() != marker)
        .nth(1)
        .map(|path| std::env::split_paths(OsStr::new(path.trim())).collect())
        .unwrap_or_default()
}

fn common_node_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        if let Some(program_files) = std::env::var_os("ProgramFiles") {
            dirs.push(PathBuf::from(program_files).join("nodejs"));
        }
        if let Some(app_data) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(app_data).join("npm"));
        }
    }
    #[cfg(not(windows))]
    {
        dirs.extend(
            ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/home/linuxbrew/.linuxbrew/bin"]
                .map(PathBuf::from),
        );
        if let Some(home) = dirs::home_dir() {
            dirs.extend(
                [
                    ".volta/bin",
                    ".asdf/shims",
                    ".local/share/mise/shims",
                    ".local/share/fnm/aliases/default/bin",
                    "Library/Application Support/fnm/aliases/default/bin",
                    ".local/bin",
                ]
                .map(|dir| home.join(dir)),
            );
            dirs.extend(nvm_dirs(&home.join(".nvm/versions/node")));
        }
    }
    dirs
}

/// nvm's per-version bin directories, newest version first.
#[cfg(not(windows))]
fn nvm_dirs(root: &Path) -> Vec<PathBuf> {
    let mut versions: Vec<(Vec<u64>, PathBuf)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let version = entry
                .file_name()
                .to_string_lossy()
                .trim_start_matches('v')
                .split('.')
                .map(|part| part.parse().unwrap_or(0))
                .collect();
            (version, entry.path().join("bin"))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().map(|(_, dir)| dir).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_path_ignores_startup_banners() {
        let joined = std::env::join_paths(["/a/bin", "/b/bin"]).unwrap();
        let stdout = format!("Welcome!\n__M__\n{}\nbye\n", joined.to_string_lossy());
        assert_eq!(
            parse_shell_path(&stdout, "__M__"),
            vec![PathBuf::from("/a/bin"), PathBuf::from("/b/bin")]
        );
        assert!(parse_shell_path("only a banner\n", "__M__").is_empty());
    }

    #[test]
    fn finds_npm_in_listed_directories_and_exposes_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&empty).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(NPM_BINARIES[0]), "").unwrap();

        assert!(find_npm(std::slice::from_ref(&empty)).is_none());
        let npm = find_npm(&[empty.clone(), bin.clone()]).unwrap();
        assert_eq!(npm, bin.join(NPM_BINARIES[0]));

        let command = build_command(&npm, &[empty]);
        let path = command
            .as_std()
            .get_envs()
            .find_map(|(key, value)| (key == "PATH").then_some(value).flatten())
            .unwrap()
            .to_owned();
        assert_eq!(std::env::split_paths(&path).next(), Some(bin));
    }

    #[cfg(not(windows))]
    #[test]
    fn nvm_versions_are_ordered_numerically() {
        let dir = tempfile::tempdir().unwrap();
        for version in ["v9.1.0", "v20.3.0", "v18.20.1"] {
            std::fs::create_dir_all(dir.path().join(version).join("bin")).unwrap();
        }
        assert_eq!(
            nvm_dirs(dir.path()).first(),
            Some(&dir.path().join("v20.3.0/bin"))
        );
    }
}
