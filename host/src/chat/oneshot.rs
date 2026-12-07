//! Background jobs on the bot's own harness (dreaming, automatic naming, call titles): one prompt to a throwaway
//! agent.

use crate::agent::bot::{Adapter, Instructions};
use crate::hub::Hub;
use crate::store::BotConfig;
use anyhow::{Result, anyhow, bail};
use codync_agent::acp::{self, Acp, Incoming, refusal::PromptText};
use codync_agent::events::{Event, Update};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_mins(3);
const DELETE_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether the throwaway agent may use tools. A side question (`chat::side`) must not: only Claude Code
/// (`_meta.claudeCode.options.tools = []`) and `CodeBuddy` Code (`--tools "" --strict-mcp-config
/// --no-session-persistence`) have a verified way to open without tools; any other harness is refused rather
/// than run with its own tools.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tools {
    On,
    Off,
}

/// How [`one_shot_with`] disables tools and session persistence when [`Tools::Off`] is requested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolSuppression {
    ClaudeSessionOptions,
    CodeBuddyCli,
    /// Integration-tested custom ACP commands whose adapter capability is verified before `session/new`.
    VerifiedAcp {
        delete_session: bool,
    },
    Refuse,
}

/// The harness has no way to open a session without tools (`Tools::Off`).
#[derive(Debug)]
pub struct ToolsCannotBeOff;

impl std::fmt::Display for ToolsCannotBeOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("this agent can't run without tools")
    }
}

impl std::error::Error for ToolsCannotBeOff {}

/// Whether `cfg` specifies a custom ACP launch command instead of a built-in harness launcher.
pub(crate) fn has_custom_command(cfg: &BotConfig) -> bool {
    cfg.command.as_deref().map(str::trim).is_some_and(|c| !c.is_empty())
}

/// Determines the verified tool-suppression strategy for `cfg` prior to launching any ACP process.
pub fn tool_suppression(cfg: &BotConfig) -> ToolSuppression {
    if has_custom_command(cfg) {
        return ToolSuppression::VerifiedAcp { delete_session: true };
    }
    match codync_agent::backends::agent_id(&cfg.backend) {
        "claude" => ToolSuppression::ClaudeSessionOptions,
        "codebuddy" => ToolSuppression::CodeBuddyCli,
        _ => ToolSuppression::Refuse,
    }
}

/// Options attached to a throwaway Claude Code session: no built-in or MCP tools and no saved session,
/// while inheriting `~/.claude/settings.json` (Base URL / Auth Token) and the bot's own model selection.
fn claude_session_options() -> Value {
    json!({"tools": [], "persistSession": false, "strictMcpConfig": true})
}

/// Whether `cfg` is a verified CLI launch that supports disabling all tools and persistence via ACP CLI flags.
/// Custom `cfg.command` overrides are excluded because they may point to an arbitrary wrapper or fixture.
#[cfg(test)]
fn supports_no_tools_flags(cfg: &BotConfig) -> bool {
    tool_suppression(cfg) == ToolSuppression::CodeBuddyCli
}

fn append_no_tools_flags(cmd: &mut codync_agent::registry::Cmd) {
    let flags = format!("--tools {} --strict-mcp-config --no-session-persistence", codync_agent::shell::quote(""));
    if cmd.args.is_empty() {
        cmd.args = flags;
    } else {
        cmd.args.push(' ');
        cmd.args.push_str(&flags);
    }
}

struct TempSideDir(Option<std::path::PathBuf>);

impl TempSideDir {
    fn cleanup_now(&mut self) {
        if let Some(path) = self.0.take()
            && let Err(err) = std::fs::remove_dir_all(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(dir = %path.display(), error = %err, "couldn't remove temporary side directory");
        }
    }
}

impl Drop for TempSideDir {
    fn drop(&mut self) {
        self.cleanup_now();
    }
}

struct KillOnDrop(Option<Arc<Acp>>);

impl KillOnDrop {
    fn disarm(&mut self) -> Option<Arc<Acp>> {
        self.0.take()
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(acp) = self.0.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                acp.kill().await;
            });
        }
    }
}

/// Runs one prompt on a throwaway agent of the bot's harness and returns its reply.
/// Claude gets a real system prompt, no tools and no saved session while keeping the user's settings; an agent
/// with ACP `systemPrompt` gets the instructions there, other harnesses inline. None of them may remember the
/// job: an agent that saves sessions and offers `session/delete` gets the job's deleted (Codex archives it), or it
/// would show in the user's own history (#346).
pub async fn one_shot(hub: &Arc<Hub>, cfg: &BotConfig, system: &str, user: &str) -> Result<String> {
    one_shot_with(hub, cfg, system, user, Tools::On).await
}

/// [`one_shot`], with `tools` saying whether the agent may use any: [`Tools::Off`] fails on a harness that can't
/// open a session without them, before that harness or session is started.
pub async fn one_shot_with(hub: &Arc<Hub>, cfg: &BotConfig, system: &str, user: &str, tools: Tools) -> Result<String> {
    let suppression = tool_suppression(cfg);
    if tools == Tools::Off && suppression == ToolSuppression::Refuse {
        return Err(anyhow::Error::new(ToolsCannotBeOff));
    }

    let (cwd_path, mut temp_side_dir) = if tools == Tools::Off {
        let dir = crate::service::data_dir().join("background").join("side").join(uuid::Uuid::new_v4().to_string());
        tokio::fs::create_dir_all(&dir).await?;
        (dir.clone(), TempSideDir(Some(dir)))
    } else {
        let dir = crate::service::data_dir().join("background");
        tokio::fs::create_dir_all(&dir).await?;
        (dir, TempSideDir(None))
    };
    let cwd = cwd_path.to_string_lossy().into_owned();
    let profile = cfg.login_profile.as_deref();
    if crate::agent::auth::launch_reads_vault(&hub.store, &cfg.backend, profile)? {
        crate::market::vault::unlock(hub.clone()).await?;
    }
    let (env, grants) = crate::agent::auth::launch_env(&hub.store, &cfg.backend, profile)?;
    let candidates = crate::agent::bot::launch_commands(cfg)?;
    let custom_command = cfg.command.as_deref().is_some_and(|c| !c.trim().is_empty());
    let codebuddy_no_tools = tools == Tools::Off && suppression == ToolSuppression::CodeBuddyCli;
    let workspace = cwd.as_str();
    let mut conn = crate::agent::bot::start_first(candidates, &env, |candidate, mut env, _| async move {
        let (mut cmd, official_agy) =
            crate::agent::bot::resolve_candidate(&cfg.backend, custom_command, candidate, &env, false, |_| {}).await?;
        if codebuddy_no_tools {
            append_no_tools_flags(&mut cmd);
        }
        let mut command = [cmd.acp()];
        crate::agent::own_memory::turn_off(&cfg.backend, workspace, &mut env, &mut command).await;
        crate::agent::bot::start_checked_agent(
            &cfg.backend,
            official_agy,
            &command[0],
            workspace,
            &env,
            Duration::from_mins(1),
            crate::agent::bot::Background::Unreported,
        )
        .await
    })
    .await?;
    grants.held_by(&conn.acp);
    let acp = conn.acp.clone();
    let mut kill_guard = KillOnDrop(Some(acp.clone()));
    let allowed_off = match suppression {
        ToolSuppression::ClaudeSessionOptions | ToolSuppression::VerifiedAcp { .. } => {
            conn.adapter() == Adapter::Claude
        }
        ToolSuppression::CodeBuddyCli => true,
        ToolSuppression::Refuse => false,
    };
    // A harness without a way to turn tools off never gets the session: the job would run with its own tools.
    if tools == Tools::Off && !allowed_off {
        if let Some(acp) = kill_guard.disarm() {
            acp.kill().await;
        }
        temp_side_dir.cleanup_now();
        return Err(anyhow::Error::new(ToolsCannotBeOff));
    }
    let mut opened = None;
    let result = async {
        let mut params = json!({"cwd": cwd, "mcpServers": []});
        let text = match conn.instructions() {
            Instructions::ClaudeMeta => {
                params["_meta"] = json!({
                    "systemPrompt": system,
                    "claudeCode": {"options": claude_session_options()},
                });
                user.to_owned()
            }
            Instructions::SystemPrompt => {
                params["systemPrompt"] = crate::agent::bot::system_prompt(system);
                user.to_owned()
            }
            Instructions::FirstMessage => format!("{system}\n\n---\n\n{user}"),
        };
        let res = acp.request("session/new", params).await?;
        let sid = res["sessionId"].as_str().ok_or_else(|| anyhow!("agent returned no sessionId"))?.to_owned();
        opened = Some(sid.clone());
        // Same model as the bot: the harness default may be another (local) model that
        // would load next to the bot's, or a cloud one the user kept these chats away from.
        crate::agent::bot::select_model(&acp, &res, &sid, cfg).await?;
        let prompt =
            async { acp.session(&sid).prompt(json!([{"type": "text", "text": text}])).await?.response().await };
        tokio::pin!(prompt);
        let deadline = tokio::time::sleep(TIMEOUT);
        tokio::pin!(deadline);
        let mut out = String::new();
        let mut text_seen = PromptText::default();
        loop {
            tokio::select! {
                r = &mut prompt => {
                    // The prompt answer can win the select while its text updates are still queued.
                    // Both buffers see them before the refusal check; draining only `out` would miss one.
                    while let Ok(inc) = conn.rx.try_recv() {
                        if let Incoming::Update(update) = &inc
                            && let Event::Text { text, .. } = &update.event
                        {
                            text_seen.push(text);
                        }
                        if !collect(Some(inc), &mut out) {
                            bail!("the background job's agent exited");
                        }
                    }
                    let result = r.and_then(acp::codebuddy::prompt_result)?;
                    acp::refusal::prompt_result(&result, &text_seen).map_or(Ok(result), Err)?;
                    break
                }
                inc = conn.rx.recv() => {
                    if let Some(inc) = &inc
                        && let Incoming::Update(update) = inc
                        && let Event::Text { text, .. } = &update.event
                    {
                        text_seen.push(text);
                    }
                    if !collect(inc, &mut out) {
                        bail!("the background job's agent exited");
                    }
                }
                () = &mut deadline => bail!("the background job timed out"),
            }
        }
        while let Ok(inc) = conn.rx.try_recv() {
            collect(Some(inc), &mut out);
        }
        Ok(out)
    }
    .await;
    let delete_session = match suppression {
        ToolSuppression::VerifiedAcp { delete_session } => delete_session,
        ToolSuppression::ClaudeSessionOptions | ToolSuppression::CodeBuddyCli | ToolSuppression::Refuse => true,
    };
    if let Some(sid) = opened.filter(|_| delete_session && conn.deletes_sessions() && conn.adapter() != Adapter::Claude)
    {
        forget(&acp, &cfg.id, &sid).await;
    }
    if let Some(acp) = kill_guard.disarm() {
        acp.kill().await;
    }
    temp_side_dir.cleanup_now();
    result
}

/// Deletes the job's session from the agent's saved history; the job's result stands either way.
async fn forget(acp: &Acp, bot: &str, sid: &str) {
    match tokio::time::timeout(DELETE_TIMEOUT, acp.request("session/delete", json!({"sessionId": sid}))).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::warn!(
                bot,
                session = sid,
                error = format!("{error:#}"),
                "couldn't delete a background job's session"
            );
        }
        Err(_) => tracing::warn!(bot, session = sid, "deleting a background job's session timed out"),
    }
}

/// Keeps reply text; refuses anything the agent asks of us (a request dropped unanswered refuses itself). False once
/// the agent is gone.
fn collect(inc: Option<Incoming>, out: &mut String) -> bool {
    match inc {
        None | Some(Incoming::Closed { .. }) => false,
        Some(Incoming::Update(Update { event: Event::Text { text, .. }, .. })) => {
            out.push_str(&text);
            true
        }
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use codync_agent::registry::Cmd;
    use std::path::{Path, PathBuf};

    fn fixture_bot(cwd: &Path, backend: &str, extra_args: &str) -> BotConfig {
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team_agent.py");
        serde_json::from_value(json!({
            "id": "bot-1",
            "name": "Tester",
            "backend": backend,
            "cwd": cwd,
            "command": format!("{} {extra_args}", codync_agent::shell::python(&agent)),
            "notify": false,
        }))
        .expect("valid bot")
    }

    fn test_hub(dir: &Path, cfg: &BotConfig) -> Arc<Hub> {
        let store = Store::open(&dir.join("test.db")).unwrap();
        store.save_bot(cfg).unwrap();
        Hub::new(
            store,
            "test-host".into(),
            crate::remote::identity::Identity::load_or_create(dir).unwrap(),
            "test-token".into(),
            19223,
        )
    }

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("codync-oneshot-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn claude_options_inherit_settings_and_disable_tools_and_mcp() {
        let opts = claude_session_options();
        assert_eq!(opts["tools"], json!([]));
        assert_eq!(opts["persistSession"], json!(false));
        assert_eq!(opts["strictMcpConfig"], json!(true));
        assert!(opts.get("settingSources").is_none(), "must inherit ~/.claude/settings.json");
        assert!(opts.get("model").is_none(), "must not hardcode haiku");
    }

    #[test]
    fn only_standard_codebuddy_launches_accept_cli_tool_disabling_flags() {
        let bot = |backend: &str, command: Option<&str>| -> BotConfig {
            serde_json::from_value(json!({
                "id": "b", "name": "B", "backend": backend, "cwd": "/tmp", "command": command,
            }))
            .unwrap()
        };
        assert!(supports_no_tools_flags(&bot("codebuddy", None)));
        assert!(supports_no_tools_flags(&bot("codebuddy-code", None)));
        assert!(supports_no_tools_flags(&bot("codebuddy", Some("   "))));
        assert!(!supports_no_tools_flags(&bot("codebuddy", Some("custom-codebuddy"))));
        assert!(!supports_no_tools_flags(&bot("workbuddy", None)));
        assert!(!supports_no_tools_flags(&bot("claude", None)));
        assert!(!supports_no_tools_flags(&bot("codex", None)));
        assert!(!supports_no_tools_flags(&bot("opencode", None)));
        assert!(!supports_no_tools_flags(&bot("cursor", None)));
        assert!(!supports_no_tools_flags(&bot("kimi", None)));
        assert!(!supports_no_tools_flags(&bot("hermes", None)));
        assert!(!supports_no_tools_flags(&bot("grok", None)));
    }

    #[test]
    fn codebuddy_no_tools_flags_are_appended_cleanly() {
        let mut cmd = Cmd { program: "codebuddy".into(), args: "--acp".into() };
        append_no_tools_flags(&mut cmd);
        let expected_empty = codync_agent::shell::quote("");
        assert_eq!(
            cmd.acp(),
            format!("codebuddy --acp --tools {expected_empty} --strict-mcp-config --no-session-persistence")
        );

        let mut bare = Cmd { program: "codebuddy".into(), args: String::new() };
        append_no_tools_flags(&mut bare);
        assert_eq!(
            bare.acp(),
            format!("codebuddy --tools {expected_empty} --strict-mcp-config --no-session-persistence")
        );
    }

    #[tokio::test]
    async fn claude_oneshot_inherits_settings_and_selects_bot_model() {
        let dir = temp();
        let mut cfg = fixture_bot(&dir, "claude", "");
        cfg.model = Some("claude-sonnet-4-6".into());
        cfg.model_options = [("effort".to_owned(), "high".to_owned())].into();
        let hub = test_hub(&dir, &cfg);

        let reply = one_shot_with(&hub, &cfg, "sys", "TRY_INSPECT", Tools::Off).await.unwrap();
        let seen: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(seen["mcpServers"], json!([]));
        assert_eq!(seen["options"], claude_session_options());
        let session_id = seen["sessionId"].as_str().expect("sessionId");
        assert!(session_id.starts_with("session"), "{session_id}");
        assert_eq!(
            seen["modelRequests"],
            json!([
                {"method": "session/set_model", "params": {"sessionId": session_id, "modelId": "claude-sonnet-4-6"}},
                {"method": "session/set_config_option", "params": {"sessionId": session_id, "configId": "effort", "value": "high"}},
            ])
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn unverified_non_claude_adapters_refuse_tools_off_before_session_new() {
        let dir = temp();
        for backend in ["codex", "opencode", "codebuddy"] {
            // Custom command fixture with --no-claude simulates any non-Claude adapter (including a custom codebuddy command).
            let cfg = fixture_bot(&dir, backend, "--no-claude");
            let hub = test_hub(&dir, &cfg);
            let err = one_shot_with(&hub, &cfg, "sys", "hello", Tools::Off).await.unwrap_err();
            assert!(err.downcast_ref::<ToolsCannotBeOff>().is_some(), "{backend}: {err:#}");
            // Tools::On still runs normally.
            let ok = one_shot_with(&hub, &cfg, "sys", "hello", Tools::On).await.unwrap();
            assert!(ok.contains("reply:"), "{backend}: {ok}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn tool_suppression_refuses_non_claude_harnesses_before_spawning() {
        let dir = temp();
        let standard = |backend: &str| -> BotConfig {
            serde_json::from_value(json!({
                "id": format!("bot-{backend}"), "name": "B", "backend": backend, "cwd": &dir,
            }))
            .unwrap()
        };
        assert_eq!(tool_suppression(&standard("claude")), ToolSuppression::ClaudeSessionOptions);
        assert_eq!(tool_suppression(&standard("codebuddy")), ToolSuppression::CodeBuddyCli);
        for backend in ["codex", "antigravity", "gemini", "opencode", "workbuddy"] {
            let cfg = standard(backend);
            assert_eq!(tool_suppression(&cfg), ToolSuppression::Refuse, "{backend}");
            let hub = test_hub(&dir, &cfg);
            let err = one_shot_with(&hub, &cfg, "sys", "hello", Tools::Off).await.unwrap_err();
            assert!(err.downcast_ref::<ToolsCannotBeOff>().is_some(), "{backend}: {err:#}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
