//! Bot and chat methods: roster, messages, uploads, memory, artifacts, routines and the bots' own MCP calls.

use super::devices::Caller;
use super::str_arg;
use crate::agent::bot::Cmd;
use crate::chat::work::{self, Steer};
use crate::hub::Hub;
use crate::store::{EntryKind, Lane};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::ops::ControlFlow;
use std::sync::Arc;

/// The methods a bot's MCP servers call the host's tools through.
const BOT_TOOL_CALLS: [&str; 7] =
    ["routineCall", "memoryCall", "chatCall", "teamCall", "manageCall", "groupWorkspaceCall", "pluginCall"];

/// Where a message's files go and are read back from: `bot`'s chat, or with `task` the thread of that task of the
/// bot's, which the thread's agent reads them from.
fn uploads_root(hub: &Hub, bot: &str, task: Option<&str>) -> Result<std::path::PathBuf> {
    let id = match task {
        Some(task) => work::thread_of(hub, bot, task)?,
        None => bot.to_owned(),
    };
    // A thread that ended over a week ago is parked: its files are still read back.
    let cfg = match hub.store.bot(&id)?.filter(|r| !r.deleted) {
        Some(row) => row.config,
        None => hub.store.parked_thread(&id)?.ok_or_else(|| anyhow!("unknown bot"))?,
    };
    Ok(crate::chat::uploads::root(&cfg))
}

/// A message's `attachments`: upload ids.
/// The app's terminal tab `tab` names (`terminal:<id>`), when given: short, of letters, digits, `:`, `-` and `_`.
fn tab_arg(b: &Value) -> Result<Option<&str>> {
    let tab = b["tab"].as_str();
    if tab.is_some_and(|t| {
        t.is_empty() || t.len() > 64 || !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_'))
    }) {
        bail!("not a terminal tab");
    }
    Ok(tab)
}

fn attachment_ids(b: &Value) -> Vec<&str> {
    b["attachments"].as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

/// What the user does to a task of a bot's box.
async fn steer_task(hub: &Arc<Hub>, steer: Steer, b: &Value) -> Result<Value> {
    let (hub, bot) = (hub.clone(), str_arg(b, "botId")?.to_owned());
    let task = b["taskId"].as_str().map(str::to_owned);
    let instead_of = b["insteadOf"].as_str().map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let named = || task.as_deref().ok_or_else(|| anyhow!("taskId required"));
        match steer {
            Steer::First => work::first(&hub, &bot, named()?),
            Steer::Now => work::cut_in(&hub, &bot, named()?, instead_of.as_deref()),
            Steer::Anyway => work::start_anyway(&hub, &bot, named()?),
            Steer::Drop => work::drop_task(&hub, &bot, named()?),
            Steer::Retry => work::retry(&hub, &bot, named()?),
            // One task, or every one that is working or waiting.
            Steer::Stop => work::stop(&hub, &bot, task.as_deref()),
            // No method asks for it.
            Steer::Replace => bail!("only the bot replaces a brief"),
        }
    })
    .await??;
    Ok(json!({}))
}

pub(super) async fn call(hub: &Arc<Hub>, caller: &Caller, method: &str, b: Value) -> Result<ControlFlow<Value, Value>> {
    if let Some(steer) = Steer::of_method(method) {
        return Ok(ControlFlow::Break(steer_task(hub, steer, &b).await?));
    }
    // A turn a network rule holds to a ceiling calls only the host's tools that read or answer the user. `botId`
    // is whoever's turn calls, a thread included. The computer and connector servers are the agent's own tools, which
    // its mode holds.
    if BOT_TOOL_CALLS.contains(&method) {
        hub.ceilings.check_tool(str_arg(&b, "botId")?, str_arg(&b, "name")?)?;
    }
    Ok(ControlFlow::Break(match method {
        "routineSchedule" => crate::routines::schedule_preview(&b, crate::store::now_ms())?,
        "routines" => hub.routines.list(str_arg(&b, "botId")?),
        "saveRoutine" => {
            let saved = hub.routines.save(hub, str_arg(&b, "botId")?, &b)?;
            work::routines_changed(hub, str_arg(&b, "botId")?);
            saved
        }
        "setRoutineEnabled" | "deleteRoutine" => {
            let (bot, id) = (str_arg(&b, "botId")?, str_arg(&b, "id")?);
            let answer = if method == "deleteRoutine" {
                hub.routines.remove(hub, bot, id)?
            } else {
                hub.routines.set_enabled(&hub.store, bot, id, b["enabled"].as_bool().context("enabled is required")?)?
            };
            work::routines_changed(hub, bot);
            answer
        }
        "runRoutine" => hub.routines.enqueue(
            &hub.store,
            str_arg(&b, "botId")?,
            str_arg(&b, "id")?,
            json!({"source":"test"}),
            None,
            true,
        )?,
        "continueChain" => crate::chat::team::limit::continue_chain(hub, str_arg(&b, "entryId")?)?,
        "retryRoutineRun" => hub.routines.retry(hub, str_arg(&b, "botId")?, str_arg(&b, "runId")?)?,
        "routineWebhook" => hub.routines.credentials(
            hub,
            str_arg(&b, "botId")?,
            str_arg(&b, "id")?,
            b["rotate"].as_bool().unwrap_or(false),
        )?,
        "cancelFollowUp" => hub.routines.cancel_follow_up(
            hub,
            str_arg(&b, "botId")?,
            str_arg(&b, "id")?,
            crate::routines::Cancelled::User,
        )?,
        "routineCall" => {
            let (caller, name) = (str_arg(&b, "botId")?, str_arg(&b, "name")?);
            let bot = work::acting_as(hub, caller, name)?;
            let answer = crate::routines::call(hub, &bot, caller, name, &b["arguments"])?;
            if matches!(name, "save_routine" | "set_routine_enabled" | "delete_routine") {
                work::routines_changed(hub, &bot);
            }
            answer
        }
        "memoryCall" => {
            crate::chat::memory::tool_call(hub, str_arg(&b, "botId")?, str_arg(&b, "name")?, &b["arguments"]).await?
        }
        "chatCall" => {
            let (bot, name) = (str_arg(&b, "botId")?, str_arg(&b, "name")?);
            work::refuse_chat_only(hub, bot, name)?;
            if work::TOOLS.contains(&name) {
                work::call(hub, bot, name, &b["arguments"]).await?
            } else if name == work::ask_chat::TOOL {
                work::ask_chat::ask(hub, bot, &b["arguments"]).await?
            } else if crate::chat::profile::TOOLS.contains(&name) {
                crate::chat::profile::call(hub, bot, name, &b["arguments"]).await?
            } else if name == crate::chat::decision::TOOL {
                crate::chat::decision::ask(hub, bot, &b["arguments"]).await?
            } else if name == crate::chat::skills::TOOL {
                crate::chat::skills::call(hub, bot, &b["arguments"]).await?
            } else if crate::chat::fallbacks::TOOLS.contains(&name) {
                crate::chat::fallbacks::call(hub, bot, name, &b["arguments"]).await?
            } else if crate::chat::artifacts::TOOLS.contains(&name) {
                crate::chat::artifacts::call(hub, bot, name, &b["arguments"]).await?
            } else if crate::dev_servers::TOOLS.contains(&name) {
                crate::dev_servers::call(hub, bot, name, &b["arguments"]).await?
            } else {
                crate::chat::outbox::call(hub, bot, name, &b["arguments"]).await?
            }
        }
        // A coding agent's session on this computer that isn't a bot (`codync-host mcp network`).
        "agentCall" => {
            let caller: crate::network::sessions::Caller =
                serde_json::from_value(b["agent"].clone()).context("agent is {kind, session, process, cwd}")?;
            // A cloud assistant's mailbox shares the sessions' keys: no session here is one.
            if caller.kind == codync_network::AgentKind::Cloud {
                bail!("a session on this computer can't be a cloud assistant");
            }
            // An outside app's token, when the session brought one (`codync-host mcp network --token`).
            let token = b["mcpToken"].as_str();
            crate::chat::team::assistant::local_call(hub, &caller, token, str_arg(&b, "name")?, &b["arguments"]).await?
        }
        // The turn tier: a coding agent's hook asks whether letters wait (`codync-host network hook`).
        "networkHook" => {
            use crate::network::sessions;
            let kind: codync_network::AgentKind = serde_json::from_value(b["kind"].clone()).context("kind")?;
            if kind == codync_network::AgentKind::Cloud {
                bail!("a session on this computer can't be a cloud assistant");
            }
            let ask = crate::chat::team::mailbox::HookAsk {
                told: b["told"].as_str(),
                failed: b["failed"].as_str(),
                tier: if b["push"] == true { sessions::Tier::Push } else { sessions::Tier::Turn },
                wait: std::time::Duration::from_secs(b["waitSecs"].as_u64().unwrap_or(0)),
            };
            crate::chat::team::mailbox::hook(hub, kind, str_arg(&b, "session")?, ask).await?
        }
        "teamCall" => {
            let (caller, name) = (str_arg(&b, "botId")?, str_arg(&b, "name")?);
            let bot = work::acting_as(hub, caller, name)?;
            crate::chat::team::call_async(hub, &bot, caller, name, &b["arguments"]).await?
        }
        "manageCall" => {
            let (bot, name) = (str_arg(&b, "botId")?, str_arg(&b, "name")?);
            crate::chat::manage::call(hub, bot, name, &b["arguments"]).await?
        }
        "groupWorkspaceTools" => {
            let bot_id = str_arg(&b, "botId")?;
            let tools = match hub.store.bot(bot_id)?.filter(|r| !r.deleted) {
                Some(row) if row.config.is_room() => {
                    let ws = hub.remote_workspace_for(bot_id).or(row.config.remote_group_workspace);
                    match ws {
                        Some(ws) if ws.access.is_enabled() => crate::network::workspace_proxy::mcp_tools(ws.access),
                        _ => Vec::new(),
                    }
                }
                _ => Vec::new(),
            };
            json!({"tools": tools})
        }
        "groupWorkspaceCall" => {
            let (bot_id, tool_name) = (str_arg(&b, "botId")?, str_arg(&b, "name")?);
            let row = hub.store.bot(bot_id)?.filter(|r| !r.deleted).context("unknown bot")?;
            anyhow::ensure!(
                row.config.is_room(),
                "remote group workspace tools are only available to group reply threads"
            );
            let ws = hub
                .remote_workspace_for(bot_id)
                .or_else(|| row.config.remote_group_workspace.clone())
                .context("no remote group workspace is bound to this room thread")?;
            anyhow::ensure!(ws.access.is_enabled(), "remote workspace access is disabled");
            let req = crate::network::workspace_proxy::parse_tool_request(tool_name, &b["arguments"])?;
            if req.is_write() && !ws.access.allows_write() {
                bail!("remote workspace access is read-only for this group");
            }
            let owner_id = row.config.owner();
            let caller_agent = hub
                .network
                .handle_of(owner_id)
                .with_context(|| format!("member bot {owner_id} has no network handle"))?;
            match hub.network.workspace_op(&ws.host_computer, &caller_agent, &ws.group_id, req).await? {
                codync_network::WorkspaceResponse::Ok(payload) => serde_json::to_value(payload)?,
                codync_network::WorkspaceResponse::Err { code, message } => {
                    bail!("[{}] {message}", code.as_str())
                }
            }
        }
        "pluginTools" => {
            let bot_id = str_arg(&b, "botId")?;
            let tools = hub.plugins.mcp_tools_for_bot(hub, bot_id);
            json!({"tools": tools})
        }
        "pluginCall" => {
            let (bot_id, tool_name) = (str_arg(&b, "botId")?, str_arg(&b, "name")?);
            hub.plugins.call_mcp_tool(hub, bot_id, tool_name, &b["arguments"]).await?
        }
        "workspaceAudit" => json!({"entries": hub.workspace_audit_entries()}),
        "remoteMcpTools" => crate::mcp::remote_proxy::api_tools(hub, &b)?,
        "remoteMcpCall" => crate::mcp::remote_proxy::api_call(hub, &b).await?,
        "mcpProxyAudit" => json!({"entries": hub.network.mcp_audit_entries()}),
        // A thread the user starts themselves: its first message, as a task of the bot's box, or with no `botId`
        // of the computer's box of threads without a bot, on the agent its setup names.
        "startThread" => {
            let text = str_arg(&b, "text")?.to_owned();
            // One that can't be read is refused: a thread never starts on other approvals than the user chose.
            let setup: work::Setup = match &b["setup"] {
                Value::Null => work::Setup::default(),
                setup => serde_json::from_value(setup.clone()).context("a thread's setup")?,
            };
            let bot = match b["botId"].as_str() {
                Some(bot) => bot.to_owned(),
                None if setup.backend.is_some() => work::plain::owner(hub).await?,
                None => bail!("a thread without a bot names its agent"),
            };
            // Its files, uploaded to that bot (or the box) first.
            let uploads: Vec<String> = attachment_ids(&b).into_iter().map(str::to_owned).collect();
            let (hub, owner) = (hub.clone(), bot.clone());
            let id =
                tokio::task::spawn_blocking(move || work::add_thread(&hub, &owner, &text, &uploads, setup)).await??;
            // The box a thread without a bot went to is named, so the app can show it.
            json!({"botId": bot, "taskId": id})
        }
        // What the last thread without a bot started on (`{setup}`, null when none or it can't run now): the next one
        // starts on it.
        "lastPlainThread" => {
            let hub = hub.clone();
            json!({"setup": tokio::task::spawn_blocking(move || work::plain::last(&hub)).await??})
        }
        // The user switches what one of their threads runs on (`model`: `{id, options}`), as a bot's in its chat, and
        // with `backend` the agent and login (`loginProfile`, none or empty: the agent's default) too.
        "setThreadModel" => {
            let (bot, task) = (str_arg(&b, "botId")?.to_owned(), str_arg(&b, "taskId")?.to_owned());
            // `follow`: the bot's own agent heads the thread's chain again.
            let pick = if b["follow"] == true {
                work::ThreadPick::Follow
            } else {
                let model: work::Model = serde_json::from_value(b["model"].clone()).context("a thread's model")?;
                let agent = b["backend"].as_str().map(|backend| work::ThreadAgent {
                    backend: backend.to_owned(),
                    login_profile: b["loginProfile"].as_str().filter(|p| !p.is_empty()).map(str::to_owned),
                });
                work::ThreadPick::Model(model, agent)
            };
            let hub = hub.clone();
            let switched =
                tokio::task::spawn_blocking(move || work::set_thread_model(&hub, &bot, &task, &pick)).await??;
            json!({"agentChanged": switched.agent, "loginChanged": switched.login, "onFallback": switched.on_fallback.as_str()})
        }
        // The user renames one of their threads (`title`), from its ⋯ menu.
        "renameWork" => {
            let (bot, task) = (str_arg(&b, "botId")?.to_owned(), str_arg(&b, "taskId")?.to_owned());
            let (hub, title) = (hub.clone(), str_arg(&b, "title")?.to_owned());
            tokio::task::spawn_blocking(move || work::rename(&hub, &bot, &task, &title)).await??;
            json!({})
        }
        // Ended threads older than the bots' `work` carries (of `botId`, else of every bot), newest first, a page at a
        // time: `before` the `endedAt` of the oldest the app has.
        "olderThreads" => {
            let (before, only) = (b["before"].as_i64(), b["botId"].as_str().map(str::to_owned));
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || work::archive::older(&hub, only.as_deref(), before)).await??
        }
        // A thread's transcript, for its details: no chat an app holds has it.
        "threadEntries" => work::entries(hub, str_arg(&b, "botId")?, str_arg(&b, "threadId")?, 500)?,
        // An app shows a thread: its pull request is looked up again (at most once a minute), and comes in its
        // `work[].pr` and in the answer (`{pr}`), which is how an older thread, past `work`, gets it.
        "refreshThreadPr" => {
            let pr = work::pull::shown(hub, str_arg(&b, "botId")?, str_arg(&b, "threadId")?).await;
            json!({"pr": pr})
        }
        "history" => {
            let bot = str_arg(&b, "botId")?;
            let before = b["beforeSeq"].as_i64().unwrap_or(i64::MAX);
            let limit = b["limit"].as_i64().unwrap_or(100).clamp(1, 500);
            json!({"entries": hub.store.history(bot, before, limit)?})
        }
        // Notices between a bot and one peer (the newest 200), for the read-only bot conversation sheet.
        "botConversation" => {
            json!({"entries": hub.store.bot_conversation(str_arg(&b, "botId")?, str_arg(&b, "peerId")?, 200)?})
        }
        "createBot" => {
            let mut b = b;
            // Only a bot's `create_bot` records who made one.
            b["createdBy"] = Value::Null;
            if let Some(target) = b["targetHost"].as_str().map(str::trim).filter(|s| !s.is_empty())
                && let Some(res) = crate::chat::manage::remote_create_from_client(hub, target, &b).await?
            {
                return Ok(ControlFlow::Break(res));
            }
            let cfg = crate::agent::new_bot::with_defaults(hub, b).await?;
            let hub = hub.clone();
            json!({"bot": tokio::task::spawn_blocking(move || hub.create_bot(cfg)).await??})
        }
        // Bots from another app's export file on this computer (`import`).
        "previewImport" => crate::import::preview(&b).await?,
        "importBots" => crate::import::apply(hub, &b).await?,
        "exportBots" => crate::import::export(hub, &b).await?,
        "importSkill" => json!({"name": "codync-export", "text": crate::import::EXPORT_SKILL}),
        "listRemoteBots" => {
            let target = str_arg(&b, "targetHost")?.trim();
            if target.is_empty() {
                anyhow::bail!("`targetHost` is required");
            }
            match crate::chat::manage::remote_list_from_client(hub, target).await? {
                Some(res) => return Ok(ControlFlow::Break(res)),
                None => anyhow::bail!("`targetHost` resolves to this computer, not a remote node"),
            }
        }
        "updateRemoteBot" => {
            let target = str_arg(&b, "targetHost")?.trim();
            if target.is_empty() {
                anyhow::bail!("`targetHost` is required");
            }
            match crate::chat::manage::remote_update_from_client(hub, target, &b).await? {
                Some(res) => return Ok(ControlFlow::Break(res)),
                None => anyhow::bail!("`targetHost` resolves to this computer, not a remote node"),
            }
        }
        "deleteRemoteBot" => {
            let target = str_arg(&b, "targetHost")?.trim();
            if target.is_empty() {
                anyhow::bail!("`targetHost` is required");
            }
            match crate::chat::manage::remote_delete_from_client(hub, target, &b).await? {
                Some(res) => return Ok(ControlFlow::Break(res)),
                None => anyhow::bail!("`targetHost` resolves to this computer, not a remote node"),
            }
        }
        "updateBot" => {
            if let Some(target) = b["targetHost"].as_str().map(str::trim).filter(|s| !s.is_empty())
                && let Some(res) = crate::chat::manage::remote_update_from_client(hub, target, &b).await?
            {
                return Ok(ControlFlow::Break(res));
            }
            let hub = hub.clone();
            let updated = tokio::task::spawn_blocking(move || {
                let bot = hub.update_bot(&b)?;
                // Its `maxThreads` may have made room.
                work::dispatch(&hub, b["id"].as_str().unwrap_or_default());
                anyhow::Ok(bot)
            });
            json!({"bot": updated.await??})
        }
        // The roster as the user dragged it, top first.
        "reorderBots" => {
            let ids: Vec<String> = serde_json::from_value(b["ids"].clone()).context("ids is required")?;
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || hub.reorder_bots(&ids)).await??;
            json!({})
        }
        // Every bot in section `from` moves to `to`; `null` or an empty name removes the section.
        "renameSection" => {
            const TO: &str = "`to` must be a section name or null";
            let from = str_arg(&b, "from")?.to_owned();
            // A missing `to` is refused, not read as null: a client bug must not strip every section.
            let to: Option<String> = serde_json::from_value(b.get("to").cloned().context(TO)?).context(TO)?;
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || hub.rename_section(&from, to.as_deref())).await??;
            json!({})
        }
        // A terminal where the bot's code work is (its default project, else its own folder): the user's own shell there (`termInput` / `termResize` / `termClose` and
        // `/term/<id>` as for a setup terminal), one per app tab (`tab`, optional). Opening it again while it runs returns the same one.
        "botTerminal" => {
            let bot_id = str_arg(&b, "botId")?;
            let cfg = hub.store.bot(bot_id)?.filter(|row| !row.deleted).map(|row| row.config).context("unknown bot")?;
            let (cols, rows) = super::host::term_size(&b);
            let folder = std::path::Path::new(crate::agent::workspace::work_folder(&cfg));
            json!({"term": hub.terms.shell(bot_id, tab_arg(&b)?, folder, cols, rows)?})
        }
        // The app closed terminal tab `tab`: its shells end, on every bot it was shown for.
        "botTerminalClose" => {
            hub.terms.close_shells(tab_arg(&b)?.context("`tab` is required")?);
            json!({})
        }
        // The apps name a dev server, and never send a command.
        "devServerStop" => {
            crate::dev_servers::stop(hub, str_arg(&b, "botId")?, str_arg(&b, "id")?, "user").await?;
            json!({})
        }
        "devServerRestart" => {
            crate::dev_servers::restart(hub, str_arg(&b, "botId")?, str_arg(&b, "id")?).await?;
            json!({})
        }
        "devServerRemove" => {
            crate::dev_servers::remove(hub, str_arg(&b, "botId")?, str_arg(&b, "id")?)?;
            json!({})
        }
        "devServerLogs" => {
            json!({"text": crate::dev_servers::shown_logs(hub, str_arg(&b, "botId")?, str_arg(&b, "id")?).await?})
        }
        "deleteBot" => {
            if let Some(target) = b["targetHost"].as_str().map(str::trim).filter(|s| !s.is_empty())
                && let Some(res) = crate::chat::manage::remote_delete_from_client(hub, target, &b).await?
            {
                return Ok(ControlFlow::Break(res));
            }
            hub.delete_bot(str_arg(&b, "botId")?)?;
            json!({})
        }
        // The user's answer about using the bot's default project's own agent config in its chat (`on`), from the
        // chat's offer (`via` `offer`) or its settings.
        "setProjectSettings" => {
            let id = str_arg(&b, "botId")?.to_owned();
            let on = b["on"].as_bool().context("`on` is required")?;
            let via = if b["via"].is_null() {
                crate::agent::project_settings::Via::Settings
            } else {
                serde_json::from_value(b["via"].clone()).context("`via` is `offer` or `settings`")?
            };
            let hub = hub.clone();
            let bot = tokio::task::spawn_blocking(move || crate::agent::project_settings::set(&hub, &id, on, via));
            json!({"bot": bot.await??})
        }
        // A server of a bot's project `.mcp.json` didn't start (`agent::project_settings::run`): the chat says so.
        "projectMcpFailed" => {
            crate::agent::project_settings::mcp_failed(
                hub,
                str_arg(&b, "botId")?,
                str_arg(&b, "name")?,
                serde_json::from_value(b["stage"].clone()).context("`stage` is `start` or `exit`")?,
                str_arg(&b, "error")?,
            )?;
            json!({})
        }
        // The user makes this bot the lead, in place of the one before.
        "setLead" => {
            crate::chat::lead::set(hub, str_arg(&b, "botId")?)?;
            json!({})
        }
        "markRead" => {
            hub.mark_read(str_arg(&b, "botId")?)?;
            json!({})
        }
        // One chunk of a file for a later `send` (`attachments`); base64 `data` at `offset`.
        "upload" => {
            use base64::Engine as _;
            // Without a bot: a file a thread without one starts with, in the computer's box of them.
            let bot = match b["botId"].as_str() {
                Some(bot) => bot.to_owned(),
                None => work::plain::owner(hub).await?,
            };
            // A file for an archived thread's message: the thread comes back first, as the message brings it.
            if let Some(task) = b["taskId"].as_str() {
                work::archive::bring_back(hub, &bot, task)?;
            }
            let root = uploads_root(hub, &bot, b["taskId"].as_str())?;
            let (id, name) = (str_arg(&b, "uploadId")?.to_owned(), str_arg(&b, "name")?.to_owned());
            let data =
                base64::engine::general_purpose::STANDARD.decode(str_arg(&b, "data")?).context("invalid data")?;
            let (offset, done) = (b["offset"].as_u64().unwrap_or(0), b["done"] == true);
            let attachment = tokio::task::spawn_blocking(move || {
                crate::chat::uploads::append(&root, &id, &name, offset, &data, done)
            })
            .await??;
            json!({"attachment": attachment})
        }
        // A sent file, back in chunks (chat previews on other devices).
        "readUpload" => {
            use base64::Engine as _;
            let root = uploads_root(hub, str_arg(&b, "botId")?, b["taskId"].as_str())?;
            let id = str_arg(&b, "uploadId")?.to_owned();
            let offset = b["offset"].as_u64().unwrap_or(0);
            let (data, size) =
                tokio::task::spawn_blocking(move || crate::chat::uploads::read(&root, &id, offset, 384 * 1024))
                    .await??;
            json!({"data": base64::engine::general_purpose::STANDARD.encode(data), "size": size})
        }
        // A chat attachment opened straight into the right-hand preview: the same controlled text/PDF/spreadsheet
        // shape as a workspace file, read from the upload store that already serves local and remote chats — or,
        // when the caller names the message a bot shared the file in (`entryId`), from that bot's published
        // snapshot, so a format only the host can read (a legacy `.xls`) previews for a shared file too.
        "previewAttachment" => {
            use crate::api::workspace::{
                MAX_PREVIEW_DOCX_BYTES, MAX_PREVIEW_PDF_BYTES, is_docx, is_html, is_pdf, is_xls, is_xlsx, parse_xls,
                parse_xlsx, text_kind,
            };
            use base64::Engine as _;
            let (bytes, name) = if let Some(entry_id) = b["entryId"].as_str() {
                let bot = str_arg(&b, "botId")?.to_owned();
                let file_id = str_arg(&b, "uploadId")?.to_owned();
                let entry = hub.store.entry(entry_id).ok_or_else(|| anyhow!("unknown file message"))?;
                ensure!(entry.kind == EntryKind::Agent.as_str() && entry.data["final"] == true, "not a file message");
                ensure!(
                    entry.bot_id == bot && entry.data["author"].as_str() == Some(bot.as_str()),
                    "not a bot chat file"
                );
                ensure!(hub.store.bot(&bot)?.is_some_and(|row| !row.deleted), "unknown bot");
                let meta: crate::chat::files::SharedFile = entry.data["files"]
                    .as_array()
                    .and_then(|files| files.iter().find(|file| file["id"].as_str() == Some(file_id.as_str())))
                    .cloned()
                    .ok_or_else(|| anyhow!("file does not belong to this message"))
                    .and_then(|value| serde_json::from_value(value).map_err(Into::into))?;
                let limit = if is_pdf(&meta.name) { MAX_PREVIEW_PDF_BYTES } else { 16 * 1024 * 1024 };
                ensure!(meta.size <= limit as u64, "file exceeds the preview limit");
                let root = crate::chat::files::root(&bot);
                let name = meta.name.clone();
                let bytes = tokio::task::spawn_blocking(move || {
                    let mut bytes = Vec::with_capacity(meta.size as usize);
                    while (bytes.len() as u64) < meta.size {
                        let chunk = crate::chat::files::read(&root, &meta, bytes.len() as u64)?;
                        ensure!(!chunk.is_empty(), "shared file is missing or damaged");
                        bytes.extend_from_slice(&chunk);
                    }
                    Ok::<_, anyhow::Error>(bytes)
                })
                .await??;
                (bytes, name)
            } else {
                let root = uploads_root(hub, str_arg(&b, "botId")?, b["taskId"].as_str())?;
                let id = str_arg(&b, "uploadId")?.to_owned();
                tokio::task::spawn_blocking(move || {
                    let (path, meta) = crate::chat::uploads::resolve(&root, &id)?;
                    let name = meta["name"].as_str().unwrap_or_default().to_owned();
                    let limit = if is_pdf(&name) { MAX_PREVIEW_PDF_BYTES } else { 16 * 1024 * 1024 };
                    std::fs::metadata(&path)?
                        .len()
                        .le(&(limit as u64))
                        .then_some(())
                        .ok_or_else(|| anyhow!("file exceeds the preview limit"))?;
                    Ok::<_, anyhow::Error>((std::fs::read(path)?, name))
                })
                .await??
            };
            if let Some(kind) = text_kind(&name) {
                let content = String::from_utf8(bytes).context("file is not valid UTF-8 text")?;
                json!({"relativePath": name, "kind": kind, "content": content})
            } else if is_pdf(&name) {
                json!({"relativePath": name, "kind": "pdf", "encoding": "base64", "data": base64::engine::general_purpose::STANDARD.encode(bytes)})
            } else if is_html(&name) {
                let content = String::from_utf8(bytes).map_err(|_| anyhow!("HTML preview is not valid UTF-8"))?;
                json!({"relativePath": name, "kind": "html", "content": content})
            } else if is_docx(&name) {
                ensure!(bytes.len() <= MAX_PREVIEW_DOCX_BYTES, "DOCX exceeds the preview limit");
                json!({"relativePath": name, "kind": "docx", "encoding": "base64", "data": base64::engine::general_purpose::STANDARD.encode(bytes)})
            } else if is_xlsx(&name) || is_xls(&name) {
                let sheets = if is_xlsx(&name) { parse_xlsx(&bytes)? } else { parse_xls(&bytes)? };
                json!({"relativePath": name, "kind": "sheet", "sheets": sheets})
            } else {
                bail!("unsupported preview file type")
            }
        }
        "chat.annotations.list" => {
            ensure!(matches!(caller, Caller::Local), "annotations can only be read locally");
            let bot_id = str_arg(&b, "botId")?;
            hub.plugins.bridge.annotations_list(hub, bot_id, &b).map_err(anyhow::Error::new)?
        }
        "chat.annotations.save" => {
            ensure!(matches!(caller, Caller::Local), "annotations can only be saved locally");
            let bot_id = str_arg(&b, "botId")?;
            hub.plugins.bridge.annotations_save(hub, "native.preview", bot_id, &b).map_err(anyhow::Error::new)?
        }
        "chat.annotations.delete" => {
            ensure!(matches!(caller, Caller::Local), "annotations can only be deleted locally");
            let bot_id = str_arg(&b, "botId")?;
            hub.plugins.bridge.annotations_delete(hub, bot_id, &b).map_err(anyhow::Error::new)?
        }
        "send" => {
            let bot = str_arg(&b, "botId")?;
            let text = b["text"].as_str().unwrap_or_default().trim();
            let uploads = attachment_ids(&b);
            // `replyTo`: a message of this chat, or a side question's conclusion sent with `sideConclusion`.
            let reply = match b["replyTo"].as_str().filter(|id| !id.is_empty()) {
                Some(id) => Some(if let Some(conclusion) = b["sideConclusion"].as_str() {
                    crate::chat::replies::side_ask_quote(id, conclusion)?
                } else {
                    crate::chat::replies::quote(&hub.store, bot, id, b["replyPart"].as_str())?
                }),
                None => None,
            };
            if text.is_empty() && uploads.is_empty() && reply.is_none() {
                bail!("empty message");
            }
            let nonce = b["clientNonce"].as_str().unwrap_or_default();
            // `taskId`: to the thread of one of the bot's own tasks, where a running turn makes it wait as here.
            if let Some(task) = b["taskId"].as_str() {
                if reply.is_some() || !b["call"].is_null() {
                    return Err(work::ThreadRefused::error("unsupported", "a thread takes no quotes or calls".into()));
                }
                let hub = hub.clone();
                let (bot, task, text, nonce) = (bot.to_owned(), task.to_owned(), text.to_owned(), nonce.to_owned());
                let uploads: Vec<String> = uploads.into_iter().map(str::to_owned).collect();
                let sent =
                    tokio::task::spawn_blocking(move || work::message(&hub, &bot, &task, &text, &uploads, &nonce));
                return Ok(ControlFlow::Break(sent.await??));
            }
            if !nonce.is_empty()
                && let Some(e) = hub.store.find_by_nonce(bot, nonce)
            {
                return Ok(ControlFlow::Break(json!({"entry": e})));
            }
            // A thread is written to through its bot and task (`taskId`), never by its own id.
            let row = hub.store.bot(bot)?.filter(|r| !r.deleted && !r.config.is_thread());
            let row = row.ok_or_else(|| anyhow!("unknown bot"))?;
            let attachments = crate::chat::uploads::resolve_all(&crate::chat::uploads::root(&row.config), &uploads)?;
            let mut data = json!({"text": text, "clientNonce": nonce, "attachments": attachments});
            // What the user pasted rather than typed: memory never takes it as the user's own words.
            let pasted: Vec<&str> = b["pasted"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty() && text.contains(p))
                .collect();
            if !pasted.is_empty() {
                data["pasted"] = json!(pasted);
            }
            if let Some(reply) = reply {
                data["replyTo"] = reply;
            }
            if row.config.is_group() {
                let directed = b["directed"].as_bool().unwrap_or(false);
                let has_mentions = b.get("mentions").is_some_and(|v| !v.is_null());
                let mut mentions: Vec<String> = Vec::new();
                let mut has_unknown = false;
                if has_mentions {
                    let raw = b["mentions"].as_array().ok_or_else(|| anyhow!("mentions must be an array"))?;
                    for item in raw {
                        let Some(target) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                            has_unknown = true;
                            continue;
                        };
                        if target.eq_ignore_ascii_case("all") {
                            if !mentions.iter().any(|m| m.eq_ignore_ascii_case("all")) {
                                mentions.push("all".to_owned());
                            }
                            continue;
                        }
                        if target.eq_ignore_ascii_case("everyone") {
                            if !mentions.iter().any(|m| m.eq_ignore_ascii_case("everyone")) {
                                mentions.push("everyone".to_owned());
                            }
                            continue;
                        }
                        let matched = row.config.members.iter().find(|m| {
                            if crate::network::is_remote_address(m) {
                                m.eq_ignore_ascii_case(target)
                            } else {
                                m.as_str() == target
                            }
                        });
                        if let Some(canonical) = matched {
                            let is_remote = crate::network::is_remote_address(canonical);
                            let dup = mentions
                                .iter()
                                .any(|m| if is_remote { m.eq_ignore_ascii_case(canonical) } else { m == canonical });
                            if !dup {
                                mentions.push(canonical.clone());
                            }
                        } else {
                            has_unknown = true;
                        }
                    }
                }
                if directed && (mentions.is_empty() || has_unknown) {
                    bail!("unknown mention target");
                }
                if !mentions.is_empty() {
                    data["mentions"] = json!(mentions);
                }
                if directed {
                    data["directed"] = true.into();
                }
            }
            // Said on a voice call (on-device or speech to text): the apps show it in the call's conversation.
            if let Some(call) = b["call"].as_str() {
                data["call"] = crate::chat::calls::checked(call)?.into();
                crate::chat::calls::heard(hub, bot, call, caller.device_key())?;
            }
            json!({"entry": crate::chat::messages::post(hub, &row.config, data)?})
        }
        // One question beside the chat: the app keeps the side conversation and sends the main chat's snapshot;
        // nothing is written to the chat's entries.
        "sideAsk" => {
            let bot = str_arg(&b, "botId")?;
            let question = b["question"].as_str().unwrap_or_default().trim();
            if question.is_empty() {
                bail!("empty question");
            }
            let context: Vec<crate::chat::side::ContextLine> = b["context"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|line| {
                    Some(crate::chat::side::ContextLine {
                        who: line["who"].as_str()?.to_owned(),
                        text: line["text"].as_str()?.to_owned(),
                    })
                })
                .collect();
            let history: Vec<crate::chat::side::HistoryTurn> = b["history"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|turn| {
                    Some(crate::chat::side::HistoryTurn {
                        question: turn["question"].as_str()?.to_owned(),
                        answer: turn["answer"].as_str()?.to_owned(),
                    })
                })
                .collect();
            let answer = crate::chat::side::ask_read_only(hub, bot, question, &context, &history).await?;
            json!({"answer": answer})
        }
        // A voice call is on (its audio flows): the lead speaks first.
        "callStarted" => {
            let call = b["callId"].as_str().map(crate::chat::calls::checked).transpose()?;
            crate::chat::lead::call_started(hub, str_arg(&b, "botId")?, call)?;
            json!({})
        }
        // A finished voice call from an app older than `endCall`, as a line in the chat ("Voice chat · 0:16").
        "logCall" => {
            let bot = str_arg(&b, "botId")?;
            hub.store.bot(bot)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("unknown bot"))?;
            let seconds = b["seconds"].as_u64().unwrap_or(0);
            let data = json!({"text": crate::chat::calls::UNTITLED, "callSeconds": seconds});
            let e = hub.add_entry(&Lane::main(bot), EntryKind::Notice, hub.store.max_turn(bot), &data);
            json!({"entry": e})
        }
        // A voice call, owned by the host (`chat::calls`); only the device that starts it hears what its voice should
        // say.
        "startCall" => crate::chat::calls::start(hub, &b, caller.device_key()).await?,
        // `lines`: what was said on the call that the app hadn't sent yet, which the tool may hand on.
        "callTool" => {
            let call = crate::chat::calls::checked(str_arg(&b, "callId")?)?;
            let result = crate::chat::calls::tools::call(hub, call, str_arg(&b, "name")?, &b["arguments"], &b["lines"]);
            json!({"result": result.await})
        }
        "callLines" => {
            crate::chat::calls::add_lines(hub, crate::chat::calls::checked(str_arg(&b, "callId")?)?, &b["lines"])?;
            json!({})
        }
        // What a call carried, for its conversation: the chat an app holds may not reach back that far.
        "callEntries" => {
            let bot = str_arg(&b, "botId")?;
            let call = crate::chat::calls::checked(str_arg(&b, "callId")?)?;
            json!({"entries": hub.store.call_entries(bot, call, crate::chat::calls::CALL_ENTRIES)?})
        }
        "endCall" => {
            let call = crate::chat::calls::checked(str_arg(&b, "callId")?)?;
            let seconds = b["seconds"].as_u64().unwrap_or(0);
            json!({"entry": crate::chat::calls::end(hub, str_arg(&b, "botId")?, call, seconds, &b["lines"])?})
        }
        "stop" => {
            let bot = str_arg(&b, "botId")?;
            match hub.store.bot(bot)? {
                Some(row) if row.config.is_group() => crate::chat::group::stop(hub, bot),
                _ => hub.send_cmd(bot, Cmd::Stop)?,
            }
            json!({})
        }
        "cancelBotRequest" => {
            let authorized = match caller {
                Caller::Local => true,
                Caller::Device { scopes, .. } => scopes.contains(&crate::store::Scope::Control),
                Caller::Pairing { .. } => false,
            };
            ensure!(authorized, "unauthorized to cancel bot request");
            let request_id = str_arg(&b, "requestId")?.trim();
            ensure!(!request_id.is_empty(), "requestId is required");
            let bot_id = b["botId"].as_str().map(str::trim).filter(|s| !s.is_empty());
            crate::chat::team::remote::cancel_request(
                hub,
                crate::chat::team::remote::CancelCaller::LocalUser,
                bot_id,
                request_id,
            )
            .await?
        }
        // A message of the user's waiting for its turn: handled now (`steer`) or taken back (`unqueue`).
        "steer" | "unqueue" => {
            let (bot, entry_id) = (str_arg(&b, "botId")?, str_arg(&b, "entryId")?.to_owned());
            if let Some(row) = hub.store.bot(bot)?.filter(|r| !r.deleted && r.config.is_group()) {
                if b.get("taskId").is_some_and(|v| !v.is_null()) {
                    bail!("unknown task");
                }
                let queued = hub
                    .store
                    .entry(&entry_id)
                    .filter(|e| e.bot_id == bot && e.kind == EntryKind::User.as_str() && e.data["status"] == "queued");
                if queued.is_none() {
                    bail!("that message isn't waiting any more");
                }
                if method == "steer" {
                    crate::chat::group::steer(hub, &row.config, &entry_id)?;
                } else {
                    crate::chat::group::unqueue(hub, &row.config, &entry_id)?;
                }
                return Ok(ControlFlow::Break(json!({})));
            }
            // `taskId`: the message waits in the thread of one of the bot's own tasks. The caller names the task,
            // never its thread.
            let thread = b["taskId"].as_str().map(|task| work::thread_of(hub, bot, task)).transpose()?;
            if thread.is_none() && crate::store::is_thread_id(bot) {
                bail!("unknown bot");
            }
            let bot = thread.as_deref().unwrap_or(bot);
            let queued = hub
                .store
                .entry(&entry_id)
                .filter(|e| e.bot_id == bot && e.kind == EntryKind::User.as_str() && e.data["status"] == "queued");
            if queued.is_none() {
                bail!("that message isn't waiting any more");
            }
            let cmd = if method == "steer" { Cmd::Steer { entry_id } } else { Cmd::Unqueue { entry_id } };
            hub.send_cmd(bot, cmd)?;
            json!({})
        }
        // Back to the agent heading the chain: the bot's chat's own agent, or with `taskId` that task's thread's head.
        "switchBack" => {
            match b["taskId"].as_str() {
                Some(task) => {
                    let (hub, bot, task) = (hub.clone(), str_arg(&b, "botId")?.to_owned(), task.to_owned());
                    tokio::task::spawn_blocking(move || work::switch_back(&hub, &bot, &task)).await??;
                }
                None => hub.send_cmd(str_arg(&b, "botId")?, Cmd::SwitchBack)?,
            }
            json!({})
        }
        // What the user picks in a bot chat's message box (`chat::chat_model`): its own agent, login and model.
        "setChatModel" => {
            let model: work::Model = serde_json::from_value(b["model"].clone()).context("a model")?;
            let pick = crate::chat::chat_model::Pick {
                backend: str_arg(&b, "backend")?.to_owned(),
                login_profile: b["loginProfile"].as_str().filter(|p| !p.is_empty()).map(str::to_owned),
                model: model.id,
                options: model.options,
            };
            let (hub, id) = (hub.clone(), str_arg(&b, "botId")?.to_owned());
            json!({"bot": tokio::task::spawn_blocking(move || crate::chat::chat_model::set(&hub, &id, &pick)).await??})
        }
        // A turn waiting for a limit to reset (`resend` on its notice) stays as it is: its messages don't go out again.
        "cancelResend" => {
            let (hub, bot) = (hub.clone(), str_arg(&b, "botId")?.to_owned());
            let task = b["taskId"].as_str().map(str::to_owned);
            tokio::task::spawn_blocking(move || crate::agent::fallback::resend::cancel(&hub, &bot, task.as_deref()))
                .await??;
            json!({})
        }
        // Takes the chat back to one of the user's messages (`agent::bot::rewind`); `taskId` for one in a task's
        // thread. The message's text comes back for the message box.
        "rewind" | "rewindPoint" => {
            let (bot, entry_id) = (str_arg(&b, "botId")?, str_arg(&b, "entryId")?.to_owned());
            let thread = b["taskId"].as_str().map(|task| work::thread_of(hub, bot, task)).transpose()?;
            let row = hub.store.bot(bot)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("unknown bot"))?;
            if thread.is_none() && (crate::store::is_thread_id(bot) || row.config.is_group()) {
                bail!("only a bot's own chat or a task's thread can be rewound");
            }
            if method == "rewindPoint" {
                // Only a bot's own folder goes back, never a thread's.
                json!({"folder": thread.is_none() && crate::agent::bot::rewind_point(hub, &row.config, &entry_id)})
            } else {
                // A thread whose task ended has no actor: it runs for the rewind, then rests again.
                let woke = thread.as_deref().map(|t| work::wake(hub, t)).transpose()?.unwrap_or(false);
                let (reply, answer) = tokio::sync::oneshot::channel();
                let to = thread.as_deref().unwrap_or(bot);
                let sent = hub.send_cmd(to, Cmd::Rewind { entry_id, folder: b["folder"] == true, reply });
                let done = match sent {
                    Ok(()) => answer.await.map_err(|_| anyhow!("the bot stopped before it rewound")),
                    Err(error) => Err(error),
                };
                if woke {
                    work::rest(hub, bot, to);
                }
                serde_json::to_value(done??)?
            }
        }
        "newSession" => {
            hub.send_cmd(str_arg(&b, "botId")?, Cmd::NewSession)?;
            json!({})
        }
        "memory" | "memoryFile" => crate::chat::memory::call(hub, method, &b).await?,
        "library" => crate::chat::library::list(hub, str_arg(&b, "botId")?)?,
        "botDiagnostics" => bot_diagnostics(hub, &b)?,
        "readArtifact" | "renameArtifact" => crate::chat::artifacts::api(hub, method, &b).await?,
        "editHandoff" | "keepConversation" => crate::chat::handoff::call(hub, method, &b)?,
        "react" => {
            let e = hub.react(str_arg(&b, "entryId")?, str_arg(&b, "emoji")?)?;
            json!({"entry": e})
        }
        // A press on a decision card (`request_decision`): the choice is the bot's answer and the user's message.
        "respondDecision" => {
            crate::chat::decision::respond(hub, str_arg(&b, "entryId")?, str_arg(&b, "option")?, None).await?
        }
        "respondPermission" => {
            let entry_id = str_arg(&b, "entryId")?;
            let e = hub.store.entry(entry_id).ok_or_else(|| anyhow!("unknown card"))?;
            let option_id = b["optionId"].as_str().map(str::to_owned);
            hub.send_cmd(&work::card_actor(&e), Cmd::Permission { entry_id: entry_id.to_owned(), option_id })?;
            json!({})
        }
        _ => return Ok(ControlFlow::Continue(b)),
    }))
}

/// Strictly read-only, non-content operational snapshot for a single bot (`POST /api/botDiagnostics`).
fn bot_diagnostics(hub: &Hub, args: &Value) -> Result<Value> {
    let bot_id = str_arg(args, "botId")?;
    let row = hub.store.bot(bot_id)?.filter(|r| !r.deleted && !r.config.is_thread()).ok_or(super::UnknownBot)?;
    let cfg = &row.config;
    let runtime = if cfg.is_group() { hub.group_runtime(cfg) } else { hub.outside_runtime(cfg) };
    let status = runtime.status;
    let last_tool_call_at = diagnostic_last_tool_call_at(hub, cfg, &runtime);
    let active_child_count = diagnostic_active_child_count(hub, cfg);
    let last_error_code = diagnostic_last_error_code(hub, cfg, &runtime, status);
    Ok(json!({
        "botId": cfg.id,
        "status": status,
        "lastToolCallAt": last_tool_call_at,
        "activeChildCount": active_child_count,
        "lastErrorCode": last_error_code,
    }))
}

fn diagnostic_last_tool_call_at(
    hub: &Hub,
    cfg: &crate::store::BotConfig,
    runtime: &crate::hub::Runtime,
) -> Option<i64> {
    let mut latest = runtime.last_tool_call_at;
    let mut observe = |ts: Option<i64>| {
        if let Some(t) = ts {
            latest = Some(latest.map_or(t, |cur| cur.max(t)));
        }
    };
    if cfg.is_group() {
        for member in &cfg.members {
            let room_id = crate::chat::group::thread::id(&cfg.id, member);
            observe(hub.runtime(&room_id).last_tool_call_at);
        }
    } else {
        for thread in work::of(&hub.store, &cfg.id) {
            observe(hub.runtime(&thread.id).last_tool_call_at);
        }
    }
    observe(
        hub.store
            .last_of_kind(&Lane::main(&cfg.id), EntryKind::Tool, 0)
            .map(|entry| entry.updated_at.max(entry.created_at)),
    );
    latest
}

fn diagnostic_active_child_count(hub: &Hub, cfg: &crate::store::BotConfig) -> usize {
    let mut total = 0usize;
    if cfg.is_group() {
        for member in &cfg.members {
            let room_id = crate::chat::group::thread::id(&cfg.id, member);
            let rt = hub.runtime(&room_id);
            total += usize::from(rt.agent_running) + rt.background.len();
        }
        return total;
    }
    let rt = hub.runtime(&cfg.id);
    total += usize::from(rt.agent_running) + rt.background.len() + hub.dev_servers.active(&cfg.id).len();
    for thread in work::of(&hub.store, &cfg.id) {
        let trt = hub.runtime(&thread.id);
        total += usize::from(trt.agent_running) + trt.background.len();
    }
    total
}

fn diagnostic_last_error_code(
    hub: &Hub,
    cfg: &crate::store::BotConfig,
    runtime: &crate::hub::Runtime,
    status: crate::hub::BotStatus,
) -> Option<&'static str> {
    if let Some(code) = runtime.last_error_code {
        return Some(code);
    }
    if let Some(reason) = runtime.agent_step.as_ref().and_then(|step| step.reason) {
        return Some(reason.code());
    }
    if !cfg.is_group() {
        let login = crate::agent::fallback::login::of(cfg);
        if let Some(rest) = crate::agent::fallback::rest::get(&hub.store, &login, crate::store::now_ms()) {
            return Some(rest.reason.code());
        }
    }
    (status == crate::hub::BotStatus::Failed).then_some("turnFailed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Caller;
    use crate::hub::Hub;
    use crate::remote::identity::Identity;
    use crate::store::Store;
    use zip::write::SimpleFileOptions;

    struct Fixture {
        hub: Arc<Hub>,
        dir: std::path::PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("codync-attachment-preview-{}", uuid::Uuid::new_v4()));
            let cwd = dir.join("project");
            std::fs::create_dir_all(&cwd).unwrap();
            let store = Store::open(&dir.join("test.db")).unwrap();
            let cfg: BotConfig = serde_json::from_value(json!({
                "id": "b1", "name": "b", "backend": "codex", "cwd": cwd,
            }))
            .unwrap();
            store.save_bot(&cfg).unwrap();
            Self {
                hub: Hub::new(store, "test".into(), Identity::load_or_create(&dir).unwrap(), "token".into(), 0),
                dir,
            }
        }

        fn upload(&self, name: &str, bytes: &[u8]) -> String {
            let id = uuid::Uuid::new_v4().to_string();
            crate::chat::uploads::append(
                &crate::chat::uploads::root(&self.hub.store.bot("b1").unwrap().unwrap().config),
                &id,
                name,
                0,
                bytes,
                true,
            )
            .unwrap();
            id
        }

        async fn read(&self, id: &str) -> Result<Value> {
            match call(&self.hub, &Caller::Local, "previewAttachment", json!({"botId": "b1", "uploadId": id})).await? {
                ControlFlow::Break(value) | ControlFlow::Continue(value) => Ok(value),
            }
        }

        /// Publishes `bytes` as one of this bot's file snapshots and returns the id of the message sharing it.
        fn share(&self, name: &str, bytes: &[u8], data: Value) -> (String, String) {
            use sha2::{Digest as _, Sha256};
            let root = crate::chat::files::root("b1");
            std::fs::create_dir_all(&root).unwrap();
            let file = uuid::Uuid::new_v4().to_string();
            std::fs::write(root.join(&file), bytes).unwrap();
            let mut data = data;
            data["files"] = json!([{
                "id": file,
                "name": name,
                "size": bytes.len(),
                "sha256": crate::chat::files::digest_hex(&Sha256::digest(bytes)),
            }]);
            let entry = self.hub.store.insert_entry(&Lane::main("b1"), EntryKind::Agent, 1, &data).unwrap();
            (entry.id, file)
        }

        async fn read_shared(&self, entry: &str, file: &str) -> Result<Value> {
            match call(
                &self.hub,
                &Caller::Local,
                "previewAttachment",
                json!({"botId": "b1", "uploadId": file, "entryId": entry}),
            )
            .await?
            {
                ControlFlow::Break(value) | ControlFlow::Continue(value) => Ok(value),
            }
        }

        fn said(&self) -> Value {
            json!({"text": "shared", "final": true, "author": "b1"})
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn zip_bytes(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut output = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut output));
            for (name, bytes) in entries {
                writer.start_file(*name, SimpleFileOptions::default()).unwrap();
                std::io::Write::write_all(&mut writer, bytes).unwrap();
            }
            writer.finish().unwrap();
        }
        output
    }

    fn xlsx() -> Vec<u8> {
        xlsx_with(&[])
    }

    fn xlsx_with(extra: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut all: Vec<(&str, Vec<u8>)> = vec![
            ("xl/workbook.xml", br#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#.to_vec()),
            ("xl/_rels/workbook.xml.rels", br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#.to_vec()),
            ("[Content_Types].xml", br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#.to_vec()),
            ("xl/worksheets/sheet1.xml", br#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c><c r="B1"><v>3</v></c></row></sheetData></worksheet>"#.to_vec()),
        ];
        all.extend(extra.iter().cloned());
        zip_bytes(&all)
    }

    #[tokio::test]
    async fn send_accepts_an_empty_message_with_a_side_question_conclusion() {
        let hub = crate::chat::calls::context::tests::hub();
        let bot = crate::chat::calls::context::tests::bot("b1", "b", "/tmp");
        hub.store.save_bot(&bot).unwrap();
        hub.spawn_bot(bot);
        let id = "side-ask:api-conclusion";
        let sent = match call(
            &hub,
            &Caller::Local,
            "send",
            json!({"botId": "b1", "text": "", "clientNonce": "side-conclusion", "replyTo": id, "sideConclusion": "Use plan B"}),
        )
        .await
        .unwrap()
        {
            ControlFlow::Break(value) => value,
            ControlFlow::Continue(_) => panic!("send handled"),
        };
        assert_eq!(sent["entry"]["data"]["text"], "");
        assert_eq!(
            sent["entry"]["data"]["replyTo"],
            json!({"id": id, "author": "side-ask", "text": "Use plan B", "sideAsk": true})
        );
        let stored = hub.store.entry(sent["entry"]["id"].as_str().unwrap()).unwrap();
        assert_eq!(stored.data["replyTo"], sent["entry"]["data"]["replyTo"]);
        let empty = call(&hub, &Caller::Local, "send", json!({"botId": "b1", "text": ""})).await;
        assert!(empty.is_err(), "nothing to send is still refused");
    }

    #[tokio::test]
    async fn preview_attachment_supports_pdf_markdown_csv_and_xlsx() {
        let fixture = Fixture::new();
        let pdf = fixture.read(&fixture.upload("report.pdf", b"%PDF-1.4\n%%EOF\n")).await.unwrap();
        assert_eq!(pdf["kind"], "pdf");
        assert_eq!(pdf["encoding"], "base64");
        let md = fixture.read(&fixture.upload("notes.md", b"# Notes\nSecond line")).await.unwrap();
        assert_eq!(md["kind"], "document");
        assert_eq!(md["content"], "# Notes\nSecond line");
        let csv = fixture.read(&fixture.upload("data.csv", b"a,b\n1,2")).await.unwrap();
        assert_eq!(csv["kind"], "sheet");
        let xlsx = fixture.read(&fixture.upload("book.xlsx", &xlsx())).await.unwrap();
        assert_eq!(xlsx["kind"], "sheet");
        assert_eq!(xlsx["sheets"][0]["name"], "Data");
    }

    #[tokio::test]
    async fn preview_attachment_rejects_invalid_ids_unknown_bots_and_oversized_files() {
        let fixture = Fixture::new();
        assert!(fixture.read("not-a-uuid").await.is_err(), "an upload id is a UUID");
        assert!(
            call(
                &fixture.hub,
                &Caller::Local,
                "previewAttachment",
                json!({"botId": "chief@oracle", "uploadId": uuid::Uuid::new_v4().to_string()})
            )
            .await
            .is_err(),
            "a network bot isn't owned by this host"
        );
        assert!(
            call(
                &fixture.hub,
                &Caller::Local,
                "previewAttachment",
                json!({"botId": "missing", "uploadId": uuid::Uuid::new_v4().to_string()})
            )
            .await
            .is_err(),
            "an unknown bot is an error"
        );
        let id = fixture.upload("big.pdf", &[]);
        let root = crate::chat::uploads::root(&fixture.hub.store.bot("b1").unwrap().unwrap().config);
        let path = crate::chat::uploads::path_of(&root, &json!({"id": id, "name": "big.pdf"})).unwrap();
        std::fs::write(path, vec![b'x'; 16 * 1024 * 1024 + 1]).unwrap();
        assert!(fixture.read(&id).await.is_err(), "PDFs over 16 MiB are refused");
    }

    #[tokio::test]
    async fn preview_attachment_rejects_zip_bombs() {
        let fixture = Fixture::new();
        let bomb = zip_bytes(&[(
            "sheet.xml",
            vec![b'x'; usize::try_from(32 * 1024 * 1024 + 1).expect("test limit fits usize")],
        )]);
        let id = fixture.upload("bomb.xlsx", &bomb);
        assert!(fixture.read(&id).await.is_err(), "a workbook that expands past 32 MiB is refused");
    }

    #[tokio::test]
    async fn preview_attachment_reads_a_file_a_bot_shared() {
        let fixture = Fixture::new();
        let (entry, file) = fixture.share("book.xlsx", &xlsx(), fixture.said());
        let shared = fixture.read_shared(&entry, &file).await.unwrap();
        assert_eq!(shared["kind"], "sheet");
        assert_eq!(shared["sheets"][0]["name"], "Data");
        // A snapshot longer than one read chunk is read whole, not truncated at the chunk boundary.
        let big = format!("{}TAIL", "a".repeat(500 * 1024));
        let (entry, file) = fixture.share("notes.md", big.as_bytes(), fixture.said());
        let shared = fixture.read_shared(&entry, &file).await.unwrap();
        assert_eq!(shared["kind"], "document");
        assert_eq!(shared["content"].as_str(), Some(big.as_str()));
    }

    #[tokio::test]
    async fn preview_attachment_refuses_anything_but_the_callers_own_final_file_message() {
        let fixture = Fixture::new();
        let (entry, file) = fixture.share("book.xlsx", &xlsx(), fixture.said());
        let elsewhere = uuid::Uuid::new_v4().to_string();
        assert!(fixture.read_shared(&elsewhere, &file).await.is_err(), "an unknown message is an error");
        assert!(
            fixture.read_shared(&entry, &uuid::Uuid::new_v4().to_string()).await.is_err(),
            "a file outside this message is refused"
        );
        let (_, stranger) =
            fixture.share("book.xlsx", &xlsx(), json!({"text": "shared", "final": true, "author": "b2"}));
        assert!(fixture.read_shared(&entry, &stranger).await.is_err(), "another bot's file is not this bot's");
        let (streaming, file) = fixture.share("book.xlsx", &xlsx(), json!({"text": "working", "author": "b1"}));
        assert!(fixture.read_shared(&streaming, &file).await.is_err(), "a message still streaming is not final");
        let file = uuid::Uuid::new_v4().to_string();
        let user = fixture
            .hub
            .store
            .insert_entry(
                &Lane::main("b1"),
                EntryKind::User,
                1,
                &json!({"text": "hi", "files": [{"id": file, "name": "book.xlsx", "size": 1, "sha256": ""}]}),
            )
            .unwrap();
        assert!(fixture.read_shared(&user.id, &file).await.is_err(), "only a bot's file message is a file message");
    }

    #[tokio::test]
    async fn preview_attachment_refuses_a_shared_file_past_the_preview_limit() {
        let fixture = Fixture::new();
        let file = uuid::Uuid::new_v4().to_string();
        let entry = fixture
            .hub
            .store
            .insert_entry(
                &Lane::main("b1"),
                EntryKind::Agent,
                1,
                &json!({"text": "big", "final": true, "author": "b1", "files": [
                    {"id": file, "name": "big.pdf", "size": 16 * 1024 * 1024 + 1, "sha256": "00"}
                ]}),
            )
            .unwrap();
        assert!(fixture.read_shared(&entry.id, &file).await.is_err(), "a shared PDF over 16 MiB is refused");
    }

    #[tokio::test]
    async fn preview_attachment_supports_docx_and_html_and_chat_annotations_crud() {
        let fixture = Fixture::new();
        let docx_bytes = zip_bytes(&[
            ("[Content_Types].xml", br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#.to_vec()),
            ("word/document.xml", br#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#.to_vec()),
        ]);
        let docx = fixture.read(&fixture.upload("brief.docx", &docx_bytes)).await.unwrap();
        assert_eq!(docx["kind"], "docx");
        assert_eq!(docx["encoding"], "base64");

        let html =
            fixture.read(&fixture.upload("chart.html", b"<html><body><h1>Chart</h1></body></html>")).await.unwrap();
        assert_eq!(html["kind"], "html");
        assert!(html["content"].as_str().unwrap().contains("<h1>Chart</h1>"));

        let unwrap_cf = |res: ControlFlow<Value, Value>| -> Value {
            match res {
                ControlFlow::Break(v) | ControlFlow::Continue(v) => v,
            }
        };

        let saved = unwrap_cf(
            call(
                &fixture.hub,
                &Caller::Local,
                "chat.annotations.save",
                json!({
                    "botId": "b1",
                    "fileId": "brief.docx",
                    "relativePath": "brief.docx",
                    "fileName": "brief.docx",
                    "body": "Check paragraph 2",
                    "anchor": {
                        "page": 1,
                        "pageWidthPt": 595.28,
                        "pageHeightPt": 841.89,
                        "selectedText": "Hello",
                        "selectionRectsPt": [{ "x": 10.0, "y": 20.0, "width": 80.0, "height": 14.0 }]
                    }
                }),
            )
            .await
            .unwrap(),
        );
        let ann_id = saved["annotation"]["id"].as_str().unwrap().to_owned();
        assert_eq!(saved["annotation"]["anchor"]["selectionRectsPt"][0]["width"], 80.0);

        let listed = unwrap_cf(
            call(
                &fixture.hub,
                &Caller::Local,
                "chat.annotations.list",
                json!({ "botId": "b1", "fileId": "brief.docx" }),
            )
            .await
            .unwrap(),
        );
        assert_eq!(listed["annotations"].as_array().unwrap().len(), 1);
        assert_eq!(listed["annotations"][0]["body"], "Check paragraph 2");

        let deleted = unwrap_cf(
            call(
                &fixture.hub,
                &Caller::Local,
                "chat.annotations.delete",
                json!({ "botId": "b1", "fileId": "brief.docx", "id": ann_id }),
            )
            .await
            .unwrap(),
        );
        assert_eq!(deleted["deleted"], true);

        let listed_after = unwrap_cf(
            call(
                &fixture.hub,
                &Caller::Local,
                "chat.annotations.list",
                json!({ "botId": "b1", "fileId": "brief.docx" }),
            )
            .await
            .unwrap(),
        );
        assert_eq!(listed_after["annotations"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn cancel_bot_request_requires_local_or_control_scope() {
        let fixture = Fixture::new();
        let err_pairing =
            call(&fixture.hub, &Caller::Pairing { key: "k".into() }, "cancelBotRequest", json!({"requestId": "req-1"}))
                .await
                .unwrap_err();
        assert!(format!("{err_pairing:#}").contains("unauthorized"), "{err_pairing:#}");

        let err_read_only = call(
            &fixture.hub,
            &Caller::Device { key: "k".into(), scopes: vec![Scope::Screen] },
            "cancelBotRequest",
            json!({"requestId": "req-1"}),
        )
        .await
        .unwrap_err();
        assert!(format!("{err_read_only:#}").contains("unauthorized"), "{err_read_only:#}");

        // Caller::Local and Device with Scope::Control pass API auth and reach request validation.
        let err_control = call(
            &fixture.hub,
            &Caller::Device { key: "k".into(), scopes: vec![Scope::Control] },
            "cancelBotRequest",
            json!({"requestId": "req-missing"}),
        )
        .await
        .unwrap_err();
        assert!(format!("{err_control:#}").contains("unknown or inactive request"), "{err_control:#}");
    }

    use crate::api::{dispatch, error_status};
    use crate::hub::{AgentStep, BackgroundKind, BackgroundTask, BotStatus};
    use crate::store::{BotConfig, Scope};
    use axum::http::StatusCode;
    use std::collections::BTreeSet;
    use std::net::SocketAddr;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("codync-{tag}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("create test temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_hub(token: &str) -> (Arc<Hub>, TempDir) {
        let dir = TempDir::new("bot-diagnostics");
        let store = Store::open(std::path::Path::new(":memory:")).expect("open in-memory store");
        let identity = Identity::load_or_create(&dir.0).expect("identity");
        let hub = Hub::new(store, "diag-host".into(), identity, token.into(), 0);
        (hub, dir)
    }

    fn save_bot(hub: &Hub, value: Value) -> BotConfig {
        let cfg: BotConfig = serde_json::from_value(value).expect("valid bot config");
        hub.store.save_bot(&cfg).expect("save bot");
        cfg
    }

    fn sorted_keys(v: &Value) -> Vec<String> {
        v.as_object()
            .expect("diagnostics response must be a JSON object")
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    #[tokio::test]
    async fn diagnostics_response_has_exact_five_keys_and_valid_values() {
        let (hub, _dir) = make_hub("diag-secret-token");
        let cfg = save_bot(&hub, json!({"id": "b1", "name": "Alpha", "backend": "claude", "cwd": "/tmp"}));

        let idle =
            dispatch(&hub, &Caller::Local, "botDiagnostics", json!({"botId": "b1"})).await.expect("idle diagnostics");
        assert_eq!(sorted_keys(&idle), vec!["activeChildCount", "botId", "lastErrorCode", "lastToolCallAt", "status"]);
        assert_eq!(idle["botId"], "b1");
        assert_eq!(idle["status"], "idle");
        assert!(idle["lastToolCallAt"].is_null());
        assert_eq!(idle["activeChildCount"], 0);
        assert!(idle["lastErrorCode"].is_null());

        // Populate in-memory runtime + fallback KV rest metadata and verify projection.
        hub.set_runtime("b1", |r| {
            r.status = BotStatus::Working;
            r.agent_running = true;
            r.last_tool_call_at = Some(1_733_460_123_456);
            r.background.push(BackgroundTask {
                id: "bg-1".into(),
                kind: BackgroundKind::Shell,
                name: "build".into(),
                activity: None,
                started_at: 1_733_460_100_000,
            });
            r.agent_step = Some(AgentStep::new(&cfg, 1, Some(crate::agent::fallback::Reason::UsageLimit)));
        });
        let working = dispatch(&hub, &Caller::Local, "botDiagnostics", json!({"botId": "b1"}))
            .await
            .expect("working diagnostics");
        assert_eq!(
            sorted_keys(&working),
            vec!["activeChildCount", "botId", "lastErrorCode", "lastToolCallAt", "status"]
        );
        assert_eq!(working["status"], "working");
        assert_eq!(working["lastToolCallAt"], 1_733_460_123_456_i64);
        assert_eq!(working["activeChildCount"], 2);
        assert_eq!(working["lastErrorCode"], "usageLimit");

        // Verify fallback KV rest error code when runtime has no direct error code.
        hub.set_runtime("b1", |r| {
            r.status = BotStatus::Idle;
            r.agent_running = false;
            r.background.clear();
            r.agent_step = None;
            r.last_error_code = None;
        });
        let login = crate::agent::fallback::login::of(&cfg);
        crate::agent::fallback::rest::record(
            &hub.store,
            &login,
            crate::agent::fallback::Reason::RateLimited,
            crate::store::now_ms(),
            None,
        );
        let rested =
            dispatch(&hub, &Caller::Local, "botDiagnostics", json!({"botId": "b1"})).await.expect("rest diagnostics");
        assert_eq!(rested["lastErrorCode"], "rateLimited");

        // Verify explicit runtime error code takes precedence (e.g., timeout).
        let timeout_err = codync_agent::acp::Failure::error(
            codync_agent::acp::FailureKind::Timeout,
            "timed out with Bearer sk-never-echo /home/ubuntu/.ssh/id_rsa",
        );
        let mapped_code = crate::agent::fallback::reason::error_code(&timeout_err);
        assert_eq!(mapped_code, "timeout");
        hub.set_runtime("b1", |r| {
            r.status = BotStatus::Failed;
            r.last_error_code = Some(mapped_code);
        });
        let failed =
            dispatch(&hub, &Caller::Local, "botDiagnostics", json!({"botId": "b1"})).await.expect("failed diagnostics");
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["lastErrorCode"], "timeout");
    }

    #[tokio::test]
    async fn diagnostics_never_leaks_secrets_credentials_paths_or_chat_content() {
        let (hub, _dir) = make_hub("host-bearer-top-secret-999");
        save_bot(
            &hub,
            json!({
                "id": "b-secret",
                "name": "VaultBot",
                "backend": "claude",
                "cwd": "/home/ubuntu/.ssh/private_workspace",
                "instructions": "TOP_SECRET_SYSTEM_PROMPT_VALUE",
                "env": {"OPENAI_API_KEY": "sk-live-secret-key-12345", "COOKIE": "sid=supersecretcookie"}
            }),
        );
        let lane = Lane::main("b-secret");
        hub.store
            .insert_entry(&lane, EntryKind::User, 1, &json!({"text": "PRIVATE_USER_CHAT_BODY_42"}))
            .expect("insert user entry");
        hub.store
            .insert_entry(
                &lane,
                EntryKind::Tool,
                1,
                &json!({
                    "toolCallId": "call-1",
                    "title": "Read /etc/shadow",
                    "input": {"path": "/etc/shadow", "token": "ghp_secret_token_abc"},
                    "output": "AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI"
                }),
            )
            .expect("insert tool entry");
        let poisoned = anyhow!(
            "upstream rejected Authorization: Bearer sk-live-secret-key-12345 reading /home/ubuntu/.ssh/id_rsa"
        );
        let safe_code = crate::agent::fallback::reason::error_code(&poisoned);
        assert_eq!(safe_code, "turnFailed");
        hub.set_runtime("b-secret", |r| {
            r.status = BotStatus::Failed;
            r.activity = "Reading /etc/shadow with sk-live-secret-key-12345".into();
            r.message = Some("PRIVATE_USER_CHAT_BODY_42".into());
            r.session = Some("acp-session-secret-id-777".into());
            r.last_error_code = Some(safe_code);
        });

        let out =
            dispatch(&hub, &Caller::Local, "botDiagnostics", json!({"botId": "b-secret"})).await.expect("diagnostics");
        assert_eq!(sorted_keys(&out), vec!["activeChildCount", "botId", "lastErrorCode", "lastToolCallAt", "status"]);
        assert!(out["lastToolCallAt"].as_i64().is_some(), "timestamp projected from tool entry");
        assert_eq!(out["lastErrorCode"], "turnFailed");

        let serialized = out.to_string();
        for forbidden in [
            "host-bearer-top-secret-999",
            "sk-live-secret-key-12345",
            "supersecretcookie",
            "TOP_SECRET_SYSTEM_PROMPT_VALUE",
            "PRIVATE_USER_CHAT_BODY_42",
            "acp-session-secret-id-777",
            "/home/ubuntu/.ssh",
            "/etc/shadow",
            "ghp_secret_token_abc",
            "AWS_SECRET_ACCESS_KEY",
            "OPENAI_API_KEY",
            "Bearer",
        ] {
            assert!(!serialized.contains(forbidden), "diagnostics response leaked `{forbidden}`: {serialized}");
        }
    }

    #[tokio::test]
    async fn diagnostics_unknown_deleted_and_thread_bots_return_not_found() {
        let (hub, _dir) = make_hub("tok");
        save_bot(&hub, json!({"id": "b-del", "name": "Del", "backend": "claude", "cwd": "/tmp"}));
        hub.store.delete_bot("b-del").expect("mark deleted");
        save_bot(
            &hub,
            json!({"id": "thread-1", "name": "TaskThread", "backend": "claude", "cwd": "/tmp", "threadOf": "b-del"}),
        );

        for missing in ["no-such-bot", "b-del", "thread-1", ""] {
            let err = dispatch(&hub, &Caller::Local, "botDiagnostics", json!({"botId": missing}))
                .await
                .expect_err("must reject unknown/deleted/thread bot");
            let (status, msg) = error_status(&err);
            assert_eq!(status, StatusCode::NOT_FOUND, "bot `{missing}` must map to 404");
            assert_eq!(msg, "unknown bot");
        }

        let bad_req =
            dispatch(&hub, &Caller::Local, "botDiagnostics", json!({})).await.expect_err("missing botId must fail");
        let (status, _) = error_status(&bad_req);
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn diagnostics_is_strictly_read_only_with_no_side_effects() {
        let (hub, _dir) = make_hub("tok");
        save_bot(&hub, json!({"id": "b-ro", "name": "RO", "backend": "claude", "cwd": "/tmp"}));
        let mut events_rx = hub.events.subscribe();

        let rev_before = hub.store.bot("b-ro").expect("read bot").expect("bot exists").rev;
        let bots_before = hub.store.bots().expect("list bots").len();
        let rt_before = hub.runtime("b-ro");

        for _ in 0..3 {
            let out = dispatch(&hub, &Caller::Local, "botDiagnostics", json!({"botId": "b-ro"}))
                .await
                .expect("read-only call");
            assert_eq!(out["botId"], "b-ro");
            assert_eq!(out["status"], "idle");
        }

        let rev_after = hub.store.bot("b-ro").expect("read bot").expect("bot exists").rev;
        let bots_after = hub.store.bots().expect("list bots").len();
        let rt_after = hub.runtime("b-ro");
        assert_eq!(rev_before, rev_after, "bot rev must not change");
        assert_eq!(bots_before, bots_after, "bot table count must not change");
        assert_eq!(rt_before.status, rt_after.status);
        assert_eq!(rt_before.agent_running, rt_after.agent_running);
        assert_eq!(rt_before.last_tool_call_at, rt_after.last_tool_call_at);
        assert_eq!(rt_before.last_error_code, rt_after.last_error_code);
        assert!(events_rx.try_recv().is_err(), "botDiagnostics must not emit any hub events");
    }

    #[tokio::test]
    async fn diagnostics_enforces_http_bearer_auth_and_device_scope() {
        let (hub, _dir) = make_hub("expected-loopback-token");
        save_bot(&hub, json!({"id": "b-auth", "name": "Auth", "backend": "claude", "cwd": "/tmp"}));

        // 1. Device scope enforcement through dispatch.
        let control = Caller::Device { key: "dev1".into(), scopes: vec![Scope::Control] };
        let screen_only = Caller::Device { key: "dev2".into(), scopes: vec![Scope::Screen] };
        let no_scope = Caller::Device { key: "dev3".into(), scopes: vec![] };
        let pairing = Caller::Pairing { key: "pair1".into() };

        assert!(dispatch(&hub, &control, "botDiagnostics", json!({"botId": "b-auth"})).await.is_ok());
        for denied in [&screen_only, &no_scope, &pairing] {
            let err = dispatch(&hub, denied, "botDiagnostics", json!({"botId": "b-auth"}))
                .await
                .expect_err("caller without Scope::Control must be refused");
            let (status, _) = error_status(&err);
            assert_eq!(status, StatusCode::FORBIDDEN);
        }

        // 2. Real loopback HTTP middleware auth (401 without/wrong token, 200 valid, 404 unknown bot).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let app = crate::api::router(hub.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().expect("http client");
        let url = format!("http://{addr}/api/botDiagnostics");

        let no_auth = client.post(&url).json(&json!({"botId": "b-auth"})).send().await.expect("no-auth req");
        assert_eq!(no_auth.status(), StatusCode::UNAUTHORIZED);

        let wrong_auth = client
            .post(&url)
            .bearer_auth("wrong-token")
            .json(&json!({"botId": "b-auth"}))
            .send()
            .await
            .expect("wrong-auth req");
        assert_eq!(wrong_auth.status(), StatusCode::UNAUTHORIZED);

        let ok = client
            .post(&url)
            .bearer_auth("expected-loopback-token")
            .json(&json!({"botId": "b-auth"}))
            .send()
            .await
            .expect("ok req");
        assert_eq!(ok.status(), StatusCode::OK);
        let payload: Value = ok.json().await.expect("json response");
        assert_eq!(
            sorted_keys(&payload),
            vec!["activeChildCount", "botId", "lastErrorCode", "lastToolCallAt", "status"]
        );
        assert_eq!(payload["botId"], "b-auth");
        assert_eq!(payload["status"], "idle");

        let not_found = client
            .post(&url)
            .bearer_auth("expected-loopback-token")
            .json(&json!({"botId": "missing-bot"}))
            .send()
            .await
            .expect("404 req");
        assert_eq!(not_found.status(), StatusCode::NOT_FOUND);

        server.abort();
    }
}
