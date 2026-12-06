//! Launching Google Antigravity through its official `agy acp` server, with the
//! registry build kept as a controlled fallback.

use super::search_path::{is_executable, which};
use crate::registry::{self, Cmd};
use crate::shell;
use semver::Version;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const MIN_VERSION: Version = Version::new(1, 5, 5);
const SERVER_NAME: &str = "Antigravity ACP Server";

/// A native `agy` binary that can serve ACP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cli {
    pub path: PathBuf,
    pub version: Version,
}

/// Finds `agy` on the search path and checks its version. A binary that can't
/// be run, or that is older than `1.5.5`, is not a usable ACP candidate.
pub fn cli() -> Option<Cli> {
    let mut seen = HashSet::new();
    let candidates = which("agy").into_iter().chain(home_bin());
    for path in candidates {
        if !seen.insert(path.clone()) || !is_executable(&path) {
            continue;
        }
        if let Some(version) = version(&path)
            && version >= MIN_VERSION
        {
            return Some(Cli { path, version });
        }
    }
    None
}

fn home_bin() -> Option<PathBuf> {
    let path = dirs::home_dir()?.join(".local/bin/agy");
    is_executable(&path).then_some(path)
}

fn version(path: &Path) -> Option<Version> {
    let output = Command::new(path).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let trimmed = text.split_whitespace().find(|part| part.starts_with(|c: char| c.is_ascii_digit()))?;
    Version::parse(trimmed).ok()
}

/// The ACP command for a checked CLI. `GEMINI_HOME` from the login profile is
/// pointed at the account slot already; `--gemini-dir` repeats it explicitly so
/// the server never falls back to the user's default home.
pub fn command(cli: &Cli, env: &[(String, String)]) -> Cmd {
    let mut args = "acp".to_owned();
    if let Some(slot) = gemini_home(env) {
        args.push_str(" --gemini-dir ");
        args.push_str(&shell::quote(&slot));
        args.push_str(" --app-data-dir antigravity-acp");
    }
    Cmd { program: shell::quote(&cli.path.to_string_lossy()), args }
}

fn gemini_home(env: &[(String, String)]) -> Option<String> {
    let value = env.iter().find(|(name, _)| name == "GEMINI_HOME")?.1.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Whether the server answered like the official Antigravity ACP server with
/// the session operations Codync needs. The real 1.5.25 handshake uses both
/// `loadSession` and `sessionCapabilities.load`; either may be present.
pub fn ready(init: &Value) -> bool {
    if init["agentInfo"]["name"].as_str() != Some(SERVER_NAME) || init["protocolVersion"].as_i64() != Some(1) {
        return false;
    }
    let caps = &init["agentCapabilities"];
    let loaded = caps["loadSession"].as_bool().unwrap_or(false) || caps["sessionCapabilities"]["load"].is_object();
    let resumed = caps["sessionCapabilities"]["resume"].is_object();
    let listed = caps["sessionCapabilities"]["list"].is_object();
    loaded && resumed && listed
}

/// The registry build exists only for platforms with a downloadable binary.
/// An agent with no binary for this platform must not be offered as a build.
pub fn registry_build_available() -> bool {
    registry::agent("antigravity-acp").is_some_and(|agent| registry::launch_kind(&agent).is_some())
}

/// Removes a stale Google auth override before starting the ACP server. Only
/// the override file is touched: OAuth tokens and account files stay intact.
pub fn clear_stale_auth_state(gemini_home: Option<&str>) {
    let Some(home) = gemini_home.filter(|value| !value.trim().is_empty()) else {
        return;
    };
    let path = Path::new(home).join("antigravity-acp/acp-auth-state.json");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let stale = value.get("authType").and_then(Value::as_str) == Some("gemini-api-key")
            || value.get("type").and_then(Value::as_str) == Some("gemini-api-key")
            || value.get("provider").and_then(Value::as_str) == Some("gemini-api-key");
        if stale {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn init() -> Value {
        json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "load_session": true,
                "sessionCapabilities": {"resume": {}, "close": {}, "load": {}, "list": {}},
                "session_capabilities": {"resume": {}, "close": {}, "load": {}, "list": {}},
            },
            "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.25"},
        })
    }

    #[test]
    fn the_real_1_5_25_handshake_passes_the_gate() {
        assert!(ready(&init()));
    }

    #[test]
    fn wrong_identity_or_missing_capabilities_fail_closed() {
        let mut other = init();
        other["agentInfo"]["name"] = json!("Other ACP Server");
        assert!(!ready(&other));
        let mut old = init();
        old["protocolVersion"] = json!(0);
        assert!(!ready(&old));
        let mut partial = init();
        partial["agentCapabilities"]["sessionCapabilities"] = json!({"resume": {}});
        assert!(!ready(&partial));
    }

    #[test]
    fn the_command_points_at_the_profile_slot() {
        let cli = Cli { path: PathBuf::from("/bin/agy"), version: MIN_VERSION };
        let cmd = command(&cli, &[("GEMINI_HOME".into(), "/tmp/slot".into())]);
        assert_eq!(cmd.program, "/bin/agy");
        assert_eq!(cmd.args, "acp --gemini-dir /tmp/slot --app-data-dir antigravity-acp");
        let default = command(&cli, &[]);
        assert_eq!(default.args, "acp");
    }

    #[test]
    fn only_a_stale_api_key_override_is_removed() {
        let dir = std::env::temp_dir().join(format!("codync-agency-auth-{}", uuid::Uuid::new_v4()));
        let path = dir.join("antigravity-acp/acp-auth-state.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"authType":"gemini-api-key"}"#).unwrap();
        clear_stale_auth_state(dir.to_str());
        assert!(!path.exists());
        std::fs::write(&path, r#"{"authType":"oauth-personal"}"#).unwrap();
        clear_stale_auth_state(dir.to_str());
        assert!(path.exists(), "a Google auth state is not an override to discard");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
