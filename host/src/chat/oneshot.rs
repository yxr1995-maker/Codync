//! Background jobs on the bot's own harness (dreaming, automatic naming, call titles): one prompt to a throwaway
//! agent.

use crate::agent::bot::{Adapter, Instructions};
use crate::hub::Hub;
use crate::store::BotConfig;
use anyhow::{Result, anyhow, bail};
use codync_agent::acp::{self, Acp, Incoming};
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
    job(hub, cfg, system, user, tools, JobModel::Cheapest).await
}

/// Which model a background job runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobModel {
    /// The agent's cheapest (`codync_agent::models_chain::cheapest_model`): Claude's `haiku`, or behind a gateway,
    /// which may serve none (#772), the bot's. The other agents have none and run the bot's.
    Cheapest,
    /// The model and options the config names, as the bot's own runs (dreaming's picked one).
    AsSet,
}

/// [`one_shot`] on the model `model` says (dreaming's, `agent::fallback::dreaming`).
pub async fn one_shot_on(hub: &Arc<Hub>, cfg: &BotConfig, system: &str, user: &str, model: JobModel) -> Result<String> {
    job(hub, cfg, system, user, Tools::On, model).await
}

async fn job(
    hub: &Arc<Hub>,
    cfg: &BotConfig,
    system: &str,
    user: &str,
    tools: Tools,
    model: JobModel,
) -> Result<String> {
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
    let mut conn = crate::agent::bot::start_first(hub, candidates, &env, |candidate, mut env, _| async move {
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
        let (text, gateway) = match conn.instructions() {
            Instructions::ClaudeMeta => {
                if tools == Tools::Off {
                    params["_meta"] = json!({
                        "systemPrompt": system,
                        "claudeCode": {"options": claude_session_options()},
                    });
                    (user.to_owned(), true)
                } else {
                    let (meta, gateway) = claude_job(hub, cfg, system, &env, model).await?;
                    params["_meta"] = meta;
                    (user.to_owned(), gateway)
                }
            }
            Instructions::SystemPrompt => {
                params["systemPrompt"] = crate::agent::bot::system_prompt(system);
                (user.to_owned(), false)
            }
            Instructions::FirstMessage => (format!("{system}\n\n---\n\n{user}"), false),
        };
        let res = acp.request("session/new", params).await?;
        let sid = res["sessionId"].as_str().ok_or_else(|| anyhow!("agent returned no sessionId"))?.to_owned();
        opened = Some(sid.clone());
        // Same model as the bot: the harness default may be another (local) model that
        // would load next to the bot's, or a cloud one the user kept these chats away from;
        // also Claude's behind a gateway, which may serve no cheapest model (#772), and one the config names.
        if conn.adapter() != Adapter::Claude || gateway || matches!(model, JobModel::AsSet) {
            crate::agent::bot::select_model(&acp, &res, &sid, cfg).await?;
        }
        let prompt =
            async { acp.session(&sid).prompt(json!([{"type": "text", "text": text}])).await?.response().await };
        tokio::pin!(prompt);
        let deadline = tokio::time::sleep(TIMEOUT);
        tokio::pin!(deadline);
        let mut out = String::new();
        let answer = loop {
            tokio::select! {
                r = &mut prompt => break r,
                inc = conn.rx.recv() => {
                    if !collect(inc, &mut out) {
                        bail!("the background job's agent exited");
                    }
                }
                () = &mut deadline => bail!("the background job timed out"),
            }
        };
        // Text sent just before the answer is still queued; the refusal check reads it too.
        while let Ok(inc) = conn.rx.try_recv() {
            collect(Some(inc), &mut out);
        }
        reply(answer, out)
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

/// Set in Claude Code's environment, it sends the requests to a gateway instead of Anthropic.
const BASE_URL: &str = "ANTHROPIC_BASE_URL";

/// Claude's job: its `_meta`, with the env of the login's `settings.json` (#772), and whether its requests go to a
/// gateway, where the job runs on the bot's model rather than the cheapest.
async fn claude_job(
    hub: &Arc<Hub>,
    cfg: &BotConfig,
    system: &str,
    launch_env: &[(String, String)],
    job: JobModel,
) -> Result<(serde_json::Value, bool)> {
    let (hub, bot) = (hub.clone(), cfg.clone());
    let settings = tokio::task::spawn_blocking(move || {
        let home = crate::agent::project_settings::claude_home(&hub.store, &bot);
        home.map(|home| home.job_settings()).unwrap_or_default()
    })
    .await?;
    let gateway = behind_gateway(&settings.env, launch_env);
    let model = job_model(job, gateway, settings.model, cfg.model.as_deref());
    Ok((acp::claude::job_meta(system, settings.env, model), gateway))
}

/// Whether Claude's requests go to a gateway, which may serve no cheapest model (#772): the login's settings or the launch
/// environment set [`BASE_URL`]. Codync's own keeper doesn't count: its upstream is Anthropic.
fn behind_gateway(settings_env: &serde_json::Map<String, serde_json::Value>, launch_env: &[(String, String)]) -> bool {
    settings_env.contains_key(BASE_URL)
        || (launch_env.iter().any(|(name, _)| name == BASE_URL)
            && !crate::agent::auth::through_keeper(launch_env, BASE_URL))
}

/// The model Claude's job opens on: for [`JobModel::Cheapest`] its cheapest (`haiku`), or behind a gateway the bot's;
/// for [`JobModel::AsSet`] the config's. A model the config names is `None` here (`select_model` sets it on the session);
/// none named (also an empty `bot_model`, as for `select_model`) is, behind a gateway, the one the login's settings name.
fn job_model(job: JobModel, gateway: bool, settings_model: Option<String>, bot_model: Option<&str>) -> Option<String> {
    if job == JobModel::Cheapest && !gateway {
        return codync_agent::models_chain::cheapest_model("claude").map(str::to_owned);
    }
    settings_model.filter(|_| gateway && bot_model.is_none_or(str::is_empty))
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

/// The job's reply `out`, or the error its prompt `answer` ended in: also a refusal that carried `CodeBuddy`'s error
/// or streamed a limit notice (`acp::refusal`).
fn reply(answer: Result<serde_json::Value>, out: String) -> Result<String> {
    answer.and_then(acp::codebuddy::prompt_result).and_then(|result| acp::refusal::prompt_result(result, &out))?;
    Ok(out)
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
    use codync_agent::acp::RpcError;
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
        assert_eq!(
            seen["modelRequests"],
            json!([
                {"method": "session/set_model", "params": {"sessionId": "session", "modelId": "claude-sonnet-4-6"}},
                {"method": "session/set_config_option", "params": {"sessionId": "session", "configId": "effort", "value": "high"}},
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

    #[test]
    fn claudes_job_gets_the_settings_env_and_no_haiku_behind_a_gateway() {
        let dir = std::env::temp_dir().join(format!("codync-oneshot-env-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("profile");
        let settings =
            json!({"model": "gw-model", "env": {"ANTHROPIC_BASE_URL": "http://gw", "ANTHROPIC_AUTH_TOKEN": "t"}});
        std::fs::write(dir.join("settings.json"), settings.to_string()).expect("settings");
        let job = codync_agent::project_mcp::ClaudeHome::ConfigDir(dir.clone()).job_settings();
        std::fs::remove_dir_all(dir).expect("cleanup");
        let gateway = behind_gateway(&job.env, &[]);
        assert!(gateway);
        assert_eq!(
            job_model(JobModel::Cheapest, gateway, job.model.clone(), None).as_deref(),
            Some("gw-model"),
            "the settings' model"
        );
        assert_eq!(
            job_model(JobModel::Cheapest, gateway, job.model, Some("opus")),
            None,
            "the bot's, through select_model"
        );
        assert_eq!(
            job_model(JobModel::Cheapest, gateway, Some("gw-model".into()), Some("")).as_deref(),
            Some("gw-model"),
            "none named"
        );
        assert!(!behind_gateway(&serde_json::Map::new(), &[]));
        assert_eq!(
            job_model(JobModel::Cheapest, false, Some("gw-model".into()), Some("opus")).as_deref(),
            Some("haiku")
        );
        // As set: the config's model through select_model, or with none named the settings' behind a gateway (#772).
        assert_eq!(job_model(JobModel::AsSet, false, Some("gw-model".into()), None), None);
        assert_eq!(job_model(JobModel::AsSet, true, Some("gw-model".into()), Some("opus")), None);
        assert_eq!(job_model(JobModel::AsSet, true, Some("gw-model".into()), None).as_deref(), Some("gw-model"));
    }

    #[test]
    fn a_gateway_in_the_launch_env_counts_but_codyncs_own_keeper_doesnt() {
        let none = serde_json::Map::new();
        let var = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let gateway = [var(BASE_URL, "http://gw"), var("ANTHROPIC_AUTH_TOKEN", "t")];
        assert!(behind_gateway(&none, &gateway));
        let keeper = [var("ANTHROPIC_API_KEY", crate::keeper::PLACEHOLDER), var(BASE_URL, "http://127.0.0.1/grant")];
        assert!(!behind_gateway(&none, &keeper));
        // Another provider's key on the keeper leaves Anthropic's own gateway counted.
        let other = [var("OPENAI_API_KEY", crate::keeper::PLACEHOLDER), gateway[0].clone(), gateway[1].clone()];
        assert!(behind_gateway(&none, &other));
    }

    #[test]
    fn a_quota_notice_in_a_refusal_fails_the_job_as_a_usage_limit() {
        let refusal = json!({"stopReason": "refusal"});
        let error = reply(Ok(refusal.clone()), "Usage Limit Reached\nYou have reached your current quota.".into())
            .expect_err("a usage limit");
        let rpc = error.downcast_ref::<RpcError>().expect("an RpcError");
        assert_eq!(rpc.kind.as_deref(), Some("usage_limit_exceeded"));
        assert_eq!(
            reply(Ok(refusal), "I can't help with that.".into()).ok().as_deref(),
            Some("I can't help with that.")
        );
        let done = json!({"stopReason": "end_turn"});
        assert_eq!(reply(Ok(done), "Usage Limit Reached".into()).ok().as_deref(), Some("Usage Limit Reached"));
    }
}
