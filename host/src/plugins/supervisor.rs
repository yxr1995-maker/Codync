//! Process supervision, process-group (`Draining`) teardown, crash watchdog, and 3-crash circuit breaker.

use super::manifest::{API_VERSION, VerifiedManifest};
use super::rpc::{HostRequestHandler, RpcClient};
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::json;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::Child;
use tokio::sync::oneshot;

pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
pub const KILL_GRACE: Duration = Duration::from_millis(500);
pub const INIT_TIMEOUT: Duration = Duration::from_secs(3);
pub const MAX_CONSECUTIVE_CRASHES: u32 = 3;

pub struct RunningHandle {
    #[cfg(unix)]
    pub pgid: Option<libc::pid_t>,
    pub rpc: RpcClient,
    expected_stop: Arc<AtomicBool>,
    exit_rx: oneshot::Receiver<Option<i32>>,
}

impl RunningHandle {
    pub fn mark_expected_stop(&self) {
        self.expected_stop.store(true, Ordering::SeqCst);
    }

    /// Performs the bounded `Draining` shutdown sequence and guarantees no process-group orphans remain.
    pub async fn stop(mut self) {
        self.mark_expected_stop();
        let deadline = tokio::time::Instant::now() + DRAIN_TIMEOUT;

        // 1. Let in-flight hook calls finish up to the drain window, then send `shutdown`.
        self.rpc.wait_inflight(DRAIN_TIMEOUT).await;
        if !self.rpc.is_closed()
            && let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now())
            && !rem.is_zero()
        {
            let _ = self.rpc.request("shutdown", json!({}), rem).await;
        }

        // 2. Wait for the leader to exit cleanly within the remaining 3s window.
        let exited = match deadline.checked_duration_since(tokio::time::Instant::now()) {
            Some(rem) if !rem.is_zero() => tokio::time::timeout(rem, &mut self.exit_rx).await.is_ok(),
            _ => false,
        };

        // 3. Escalate to process-group SIGTERM -> 500ms grace -> SIGKILL if leader or descendants remain.
        #[cfg(unix)]
        if let Some(pgid) = self.pgid
            && (!exited || process_group_alive(pgid))
        {
            killpg(pgid, libc::SIGTERM);
            let grace_deadline = tokio::time::Instant::now() + KILL_GRACE;
            if !exited {
                let _ = tokio::time::timeout(KILL_GRACE, &mut self.exit_rx).await;
            }
            while process_group_alive(pgid) && tokio::time::Instant::now() < grace_deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            if process_group_alive(pgid) {
                killpg(pgid, libc::SIGKILL);
                let _ = tokio::time::timeout(Duration::from_secs(1), &mut self.exit_rx).await;
                let reap_deadline = tokio::time::Instant::now() + Duration::from_millis(300);
                while process_group_alive(pgid) && tokio::time::Instant::now() < reap_deadline {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }

        #[cfg(not(unix))]
        if !exited {
            let _ = self.exit_rx.await;
        }
    }
}

fn ensure_data_dir(verified: &VerifiedManifest) -> Result<PathBuf> {
    let data_dir = verified.plugin_dir.join("data");
    if std::fs::symlink_metadata(&data_dir).is_ok() {
        let canon = std::fs::canonicalize(&data_dir).context("canonicalizing plugin data dir")?;
        ensure!(canon.starts_with(&verified.canon_plugin_dir), "plugin data dir escapes plugin root");
        ensure!(canon.is_dir(), "plugin data path is not a directory");
        return Ok(canon);
    }
    std::fs::create_dir_all(&data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    let canon = std::fs::canonicalize(&data_dir).context("canonicalizing created plugin data dir")?;
    ensure!(canon.starts_with(&verified.canon_plugin_dir), "created plugin data dir escapes plugin root");
    Ok(canon)
}

/// Spawns one plugin child in an isolated process group, runs the `initialize` RPC handshake,
/// and invokes `on_unexpected_exit(generation, status_code)` if the child dies unexpectedly while active.
pub async fn spawn_and_initialize<F>(
    verified: &VerifiedManifest,
    generation: u64,
    host_handler: Option<HostRequestHandler>,
    on_unexpected_exit: F,
) -> Result<RunningHandle>
where
    F: FnOnce(u64, Option<i32>) + Send + 'static,
{
    let data_dir = ensure_data_dir(verified)?;
    let mut cmd = tokio::process::Command::new(&verified.canon_entry);
    cmd.current_dir(&verified.canon_plugin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .envs(build_sanitized_env(std::env::vars_os(), &verified.manifest.id, &data_dir))
        .kill_on_drop(true);

    #[cfg(unix)]
    cmd.process_group(0);

    let mut child: Child =
        cmd.spawn().with_context(|| format!("spawning plugin `{}` entrypoint", verified.manifest.id))?;
    let child_pid = child.id();
    #[cfg(unix)]
    let group_id = child_pid.and_then(|p| libc::pid_t::try_from(p).ok());

    let stdin = child.stdin.take().ok_or_else(|| anyhow!("missing child stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("missing child stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| anyhow!("missing child stderr"))?;
    let rpc = RpcClient::spawn(verified.manifest.id.clone(), stdin, stdout, stderr, host_handler);

    let expected_stop = Arc::new(AtomicBool::new(false));
    let expected_clone = Arc::clone(&expected_stop);
    let plugin_id = verified.manifest.id.clone();
    let (exit_tx, mut exit_rx) = oneshot::channel();

    tokio::spawn(async move {
        let code = match child.wait().await {
            Ok(status) => status.code(),
            Err(error) => {
                tracing::debug!(plugin = %plugin_id, %error, "waiting on plugin child failed");
                None
            }
        };
        if !expected_clone.load(Ordering::SeqCst) {
            #[cfg(unix)]
            if let Some(group_id) = group_id {
                // Clean up any leftover descendants from an unexpected plugin crash.
                if process_group_alive(group_id) {
                    killpg(group_id, libc::SIGKILL);
                }
            }
            on_unexpected_exit(generation, code);
        }
        let _ = exit_tx.send(code);
    });

    let init_params = json!({
        "apiVersion": API_VERSION,
        "pluginId": verified.manifest.id,
        "dataDir": data_dir.to_string_lossy(),
        "hostVersion": env!("CARGO_PKG_VERSION"),
    });

    let init_res = tokio::select! {
        res = rpc.request("initialize", init_params, INIT_TIMEOUT) => res,
        code = &mut exit_rx => {
            expected_stop.store(true, Ordering::SeqCst);
            #[cfg(unix)]
            if let Some(group_id) = group_id && process_group_alive(group_id) {
                killpg(group_id, libc::SIGKILL);
            }
            let detail = code.ok().flatten().map_or_else(|| "signal".to_owned(), |c| format!("exit code {c}"));
            return Err(anyhow!("plugin exited during initialize ({detail})"));
        }
    };

    match init_res {
        Ok(_) => Ok(RunningHandle {
            #[cfg(unix)]
            pgid: group_id,
            rpc,
            expected_stop,
            exit_rx,
        }),
        Err(err) => {
            expected_stop.store(true, Ordering::SeqCst);
            #[cfg(unix)]
            if let Some(group_id) = group_id {
                killpg(group_id, libc::SIGTERM);
                tokio::time::sleep(Duration::from_millis(50)).await;
                if process_group_alive(group_id) {
                    killpg(group_id, libc::SIGKILL);
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(300), &mut exit_rx).await;
            Err(err.context("plugin initialize handshake failed"))
        }
    }
}

#[cfg(unix)]
pub(crate) fn killpg(pgid: libc::pid_t, sig: libc::c_int) {
    if pgid <= 0 {
        return;
    }
    // SAFETY: `pgid` was created with `process_group(0)` for this child; negative PID signals its process group.
    if unsafe { libc::kill(-pgid, sig) } == -1 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ESRCH) {
            tracing::debug!(pgid, sig, %err, "killpg failed");
        }
    }
}

#[cfg(unix)]
pub(crate) fn process_group_alive(pgid: libc::pid_t) -> bool {
    if pgid <= 0 {
        return false;
    }
    // SAFETY: Signal 0 only checks whether any process currently exists in process group `pgid`.
    let rc = unsafe { libc::kill(-pgid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "COMSPEC",
    "PATHEXT",
    "WINDIR",
];

fn build_sanitized_env<I>(host_env: I, plugin_id: &str, data_dir: &Path) -> BTreeMap<OsString, OsString>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let mut env = BTreeMap::new();
    for (k, v) in host_env {
        if let Some(k_str) = k.to_str()
            && ENV_ALLOWLIST.iter().any(|allowed| k_str.eq_ignore_ascii_case(allowed))
        {
            env.insert(k, v);
        }
    }
    env.insert(OsString::from("HOME"), data_dir.as_os_str().to_os_string());
    env.insert(OsString::from("CODYNC_PLUGIN_ID"), OsString::from(plugin_id));
    env.insert(OsString::from("CODYNC_PLUGIN_DATA_DIR"), data_dir.as_os_str().to_os_string());
    env.insert(OsString::from("CODYNC_PLUGIN_API_VERSION"), OsString::from(API_VERSION));
    env
}

#[allow(dead_code, reason = "helper for validating canonical plugin root path containment")]
pub(crate) fn is_direct_child(root: &Path, child: &Path) -> bool {
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return false;
    };
    let Ok(canon_child) = std::fs::canonicalize(child) else {
        return false;
    };
    canon_child.parent() == Some(canon_root.as_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitized_env_allows_safe_runtime_vars_and_blocks_host_secrets() {
        let host_vars = [
            ("PATH", "/usr/bin:/bin"),
            ("LANG", "en_US.UTF-8"),
            ("LC_ALL", "en_US.UTF-8"),
            ("TZ", "UTC"),
            ("TMPDIR", "/tmp"),
            ("HOME", "/Users/host-owner"),
            ("CODYNC_HOME", "/Users/host-owner/.codync"),
            ("CODYNC_TOKEN", "host-bearer-secret"),
            ("CODYNC_MCP_TOKEN", "host-mcp-secret"),
            ("ANTHROPIC_API_KEY", "sk-ant-secret"),
            ("OPENAI_API_KEY", "sk-openai-secret"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
            ("HTTP_PROXY", "http://user:pass@proxy.local:8080"),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));

        let data_dir = Path::new("/tmp/plugins/echo/data");
        let sanitized = build_sanitized_env(host_vars, "echo", data_dir);

        assert_eq!(sanitized.get(&OsString::from("PATH")).unwrap(), "/usr/bin:/bin");
        assert_eq!(sanitized.get(&OsString::from("LANG")).unwrap(), "en_US.UTF-8");
        assert_eq!(sanitized.get(&OsString::from("TZ")).unwrap(), "UTC");
        assert_eq!(sanitized.get(&OsString::from("TMPDIR")).unwrap(), "/tmp");
        assert_eq!(sanitized.get(&OsString::from("HOME")).unwrap(), data_dir.as_os_str());
        assert_eq!(sanitized.get(&OsString::from("CODYNC_PLUGIN_ID")).unwrap(), "echo");
        assert_eq!(sanitized.get(&OsString::from("CODYNC_PLUGIN_DATA_DIR")).unwrap(), data_dir.as_os_str());
        assert_eq!(sanitized.get(&OsString::from("CODYNC_PLUGIN_API_VERSION")).unwrap(), API_VERSION);

        for secret_key in [
            "CODYNC_HOME",
            "CODYNC_TOKEN",
            "CODYNC_MCP_TOKEN",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "HTTP_PROXY",
        ] {
            assert!(!sanitized.contains_key(&OsString::from(secret_key)), "{secret_key} should not pass through");
        }
    }
}
