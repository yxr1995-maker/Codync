//! The dedicated isolated runner for a group-originated delegation.

use super::{collect, reply};
use crate::LockExt as _;
use crate::agent::bot::{
    Adapter, Background, Instructions, launch_commands, resolve_candidate, select_model, start_first,
};
use crate::hub::Hub;
use crate::sandbox::{self, Profile, Ran};
use crate::store::BotConfig;
use anyhow::{Result, anyhow, bail, ensure};
use codync_agent::acp::Acp;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::watch;

const TIMEOUT: Duration = Duration::from_mins(5);
const HARNESS: &str = "claude";
const SYSTEM: &str = "Complete the self-contained task in the user message. You have no tools, no connectors, no saved session, and no access to private or group history. Do not claim to have read or changed files. Return a concise result or explain what information is missing.";

struct ActiveRun {
    cancelled: watch::Sender<bool>,
    acp: Option<Arc<Acp>>,
}

static ACTIVE: LazyLock<Mutex<HashMap<String, ActiveRun>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Runs one task with a fresh Claude session under a fully enforced, dedicated policy.
pub(crate) async fn run(hub: &Arc<Hub>, cfg: &BotConfig, user: &str, request_id: &str) -> Result<String> {
    gate(cfg, request_id, &sandbox::support())?;
    ensure!(!crate::chat::team::delegation::stopped(hub, request_id), "group delegation was cancelled before launch");
    let (cancelled, mut cancel_rx) = watch::channel(false);
    {
        let mut active = ACTIVE.locked();
        ensure!(!active.contains_key(request_id), "delegation request is already running");
        active.insert(request_id.to_owned(), ActiveRun { cancelled, acp: None });
    }
    let _registration = Registration(request_id.to_owned());
    execute(hub, cfg, user, request_id, &mut cancel_rx).await
}

fn gate(cfg: &BotConfig, request_id: &str, support: &codync_sandbox::Support) -> Result<()> {
    ensure!(safe_id(request_id), "invalid delegation request id");
    ensure!(
        cfg.command.as_deref().is_none_or(|command| command.trim().is_empty()),
        "group delegation refuses custom commands"
    );
    ensure!(
        cfg.backend == HARNESS && codync_agent::footprint::sandbox_gap(&cfg.backend).is_none(),
        "this delegation runner supports Claude only"
    );
    ensure!(!cfg.plain, "a delegation needs a Codync-managed agent");
    ensure!(
        matches!(support, &codync_sandbox::Support::Full),
        "group delegation requires a fully enforced sandbox: {}",
        support.reason()
    );
    Ok(())
}

pub(crate) async fn stop(request_id: &str) -> bool {
    let acp = {
        let mut active = ACTIVE.locked();
        let Some(run) = active.get_mut(request_id) else { return false };
        run.cancelled.send_replace(true);
        run.acp.clone()
    };
    if let Some(acp) = acp {
        acp.kill().await;
    }
    true
}

struct Registration(String);

impl Drop for Registration {
    fn drop(&mut self) {
        ACTIVE.locked().remove(&self.0);
    }
}

async fn execute(
    hub: &Arc<Hub>,
    cfg: &BotConfig,
    user: &str,
    request_id: &str,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<String> {
    let login = cfg.login_profile.as_deref();
    if crate::agent::auth::launch_reads_vault(&hub.store, &cfg.backend, login)? {
        crate::market::vault::unlock(hub.clone()).await?;
    }
    let (mut env, grants) = crate::agent::auth::launch_env(&hub.store, &cfg.backend, login)?;
    let mut isolated = cfg.clone();
    let root = crate::service::data_dir().join("delegation").join(request_id);
    let cwd = root.join("workspace");
    let private_home = root.join("home");
    let state = root.join("state");
    let npm_cache = state.join("npm-cache");
    tokio::fs::create_dir_all(&cwd).await?;
    tokio::fs::create_dir_all(&private_home).await?;
    tokio::fs::create_dir_all(&npm_cache).await?;
    tokio::fs::create_dir_all(state.join("xdg-config")).await?;
    tokio::fs::create_dir_all(state.join("xdg-cache")).await?;
    tokio::fs::create_dir_all(state.join("xdg-state")).await?;
    tokio::fs::create_dir_all(&state).await?;
    isolated.cwd = cwd.to_string_lossy().into_owned();
    isolated.login_profile = None;
    env.retain(|(name, _)| name.starts_with("ANTHROPIC_") || name == "CLAUDE_CODE_OAUTH_TOKEN");
    env.extend([
        ("HOME".into(), private_home.to_string_lossy().into_owned()),
        ("CLAUDE_CONFIG_DIR".into(), state.to_string_lossy().into_owned()),
        ("XDG_CONFIG_HOME".into(), state.join("xdg-config").to_string_lossy().into_owned()),
        ("XDG_CACHE_HOME".into(), state.join("xdg-cache").to_string_lossy().into_owned()),
        ("XDG_STATE_HOME".into(), state.join("xdg-state").to_string_lossy().into_owned()),
        ("npm_config_cache".into(), state.join("npm-cache").to_string_lossy().into_owned()),
    ]);
    codync_agent::own_memory::turn_off(&cfg.backend, &mut env, &mut Vec::new());
    ensure!(
        !crate::chat::team::delegation::stopped(hub, request_id),
        "group delegation was cancelled before sandbox setup"
    );
    let ready = sandbox::ready(hub, Profile::Delegation, &isolated, &mut env, Some(Path::new(&cfg.cwd))).await?;
    if *cancel_rx.borrow() || crate::chat::team::delegation::stopped(hub, request_id) {
        sandbox::restore(hub, &isolated, ready.locks, Ran::Delegation).await;
        bail!("group delegation was cancelled during sandbox setup");
    }

    let result = async {
        ensure!(
            !crate::chat::team::delegation::stopped(hub, request_id),
            "group delegation was cancelled before agent start"
        );
        let candidates = launch_commands(&isolated).await?;
        let launch_cfg = isolated.clone();
        let launch_policy = ready.policy.clone();
        let launch_hub = hub.clone();
        let launch_backend = cfg.backend.clone();
        let launch_request = request_id.to_owned();
        let launch_cancel_rx = cancel_rx.clone();
        let started = start_first(hub, &isolated, candidates, &env, |candidate, mut candidate_env, _| {
            let isolated = launch_cfg.clone();
            let policy = launch_policy.clone();
            let hub = launch_hub.clone();
            let backend = launch_backend.clone();
            let request_id = launch_request.clone();
            let mut cancel_rx = launch_cancel_rx.clone();
            async move {
                let (cmd, server) = resolve_candidate(&isolated, candidate, &candidate_env, |_| {}).await?;
                let mut command = [cmd.acp()];
                command[0] =
                    sandbox::wrap_command(&std::env::current_exe()?, &command[0], &policy, &mut candidate_env)?;
                let started = tokio::select! {
                    result = crate::agent::bot::start_agent(
                        &isolated.backend,
                        server,
                        &command[0],
                        &isolated.cwd,
                        &candidate_env,
                        Duration::from_mins(1),
                        Background::Unreported,
                    ) => result?,
                    changed = cancel_rx.changed() => {
                        let _ = changed;
                        bail!("group delegation was cancelled during agent startup");
                    }
                };
                let acp = started.acp.clone();
                let registered = {
                    let mut active = ACTIVE.locked();
                    active.get_mut(&request_id).map(|run| {
                        run.acp = Some(acp.clone());
                        *run.cancelled.borrow() || *cancel_rx.borrow()
                    })
                };
                let Some(cancelled) = registered else {
                    acp.kill().await;
                    bail!("group delegation was stopped during agent startup");
                };
                if cancelled || crate::chat::team::delegation::stopped(&hub, &request_id) {
                    acp.kill().await;
                    bail!("group delegation was cancelled during agent startup");
                }
                crate::analytics::sandbox_started(&hub, Profile::Delegation, &backend);
                Ok(started)
            }
        })
        .await?;
        let mut conn = started;
        let acp = conn.acp.clone();
        let result = async {
            ensure!(conn.adapter() == Adapter::Claude, "delegation requires the native Claude adapter");
            ensure!(
                conn.instructions() == Instructions::ClaudeMeta,
                "delegation requires Claude session metadata support"
            );
            {
                let mut active = ACTIVE.locked();
                let run = active.get_mut(request_id).ok_or_else(|| anyhow!("delegation was stopped during startup"))?;
                run.acp = Some(acp.clone());
                ensure!(
                    !*run.cancelled.borrow()
                        && !*cancel_rx.borrow()
                        && !crate::chat::team::delegation::stopped(hub, request_id),
                    "group delegation was cancelled during startup"
                );
            }
            grants.held_by(&acp);
            let result = async {
                let metadata = codync_agent::acp::claude::job_meta(SYSTEM, serde_json::Map::new(), None);
                let response = acp
                    .request("session/new", json!({"cwd": isolated.cwd, "mcpServers": [], "_meta": metadata}))
                    .await?;
                let sid =
                    response["sessionId"].as_str().ok_or_else(|| anyhow!("agent returned no sessionId"))?.to_owned();
                if cfg.model.as_deref().is_some_and(|model| !model.is_empty()) {
                    select_model(&acp, &response, &sid, &isolated).await?;
                }
                let prompt =
                    async { acp.session(&sid).prompt(json!([{"type": "text", "text": user}])).await?.response().await };
                tokio::pin!(prompt);
                let deadline = tokio::time::sleep(TIMEOUT);
                tokio::pin!(deadline);
                let mut poll_shutdown = tokio::time::interval(Duration::from_secs(2));
                poll_shutdown.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut out = String::new();
                let answer = loop {
                    tokio::select! {
                        answer = &mut prompt => break answer,
                        incoming = conn.rx.recv() => {
                            if !collect(incoming, &mut out) {
                                bail!("the delegation agent exited");
                            }
                        }
                        () = &mut deadline => bail!("the group delegation timed out"),
                        changed = cancel_rx.changed() => {
                            if changed.is_err() || *cancel_rx.borrow() {
                                bail!("group delegation was cancelled");
                            }
                        }
                        _ = poll_shutdown.tick() => {
                            if crate::chat::team::delegation::stopped(hub, request_id) {
                                bail!("group delegation was cancelled or the host is stopping");
                            }
                        }
                    }
                };
                while let Ok(incoming) = conn.rx.try_recv() {
                    collect(Some(incoming), &mut out);
                }
                reply(answer, out)
            }
            .await;
            result
        }
        .await;
        acp.kill().await;
        result
    }
    .await;
    sandbox::restore(hub, &isolated, ready.locks, Ran::Delegation).await;
    result
}

fn safe_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(backend: &str, command: Option<&str>, plain: bool) -> BotConfig {
        let mut cfg: BotConfig = serde_json::from_value(json!({
            "id":"bot", "name":"Bot", "backend":backend, "cwd":"/unused", "command":command
        }))
        .expect("valid bot fixture");
        cfg.plain = plain;
        cfg
    }

    #[test]
    fn delegation_gate_requires_safe_id_native_harness_and_full_sandbox() {
        let full = codync_sandbox::Support::Full;
        let cfg = config("claude", None, false);
        assert!(gate(&cfg, "0123456789abcdef0123456789abcdef", &full).is_ok());
        assert!(gate(&cfg, "not-an-id", &full).is_err());
        assert!(gate(&config("codex", None, false), "0123456789abcdef0123456789abcdef", &full).is_err());
        assert!(
            gate(&config("claude", Some("custom command"), false), "0123456789abcdef0123456789abcdef", &full).is_err()
        );
        assert!(gate(&config("claude", None, true), "0123456789abcdef0123456789abcdef", &full).is_err());
        assert!(
            gate(&cfg, "0123456789abcdef0123456789abcdef", &codync_sandbox::Support::Unsupported("test".into()))
                .is_err()
        );
    }
}
