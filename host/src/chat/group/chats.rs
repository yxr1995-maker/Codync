//! A member's chat in a group: another chat of the bot's, with the tools, rules and instructions of its own chat
//! (`message_bot` aside, outside two bots' conversation: the room talks by @-mention), so the room never waits on the bot's own chat and the chat
//! never waits on the room. One per (member, group), with its own actor, agent process and session, kept across room
//! turns so it remembers the room, and started over after [`MAX_TURNS`] of them. It is a side row of the bot's
//! (`BotConfig::is_group_chat`) outside its box: no task, no seat under `maxThreads`. The work it starts is the bot's
//! own, in the bot's box, and reports back here (`chat::group::speak`). Since it doesn't see the bot's own chat, each
//! room turn shows it what was said there lately and the work the bot has under way ([`snapshot`]).

use crate::LockExt;
use crate::agent::bot::{Cmd, StartedBy};
use crate::chat::work::{FromGroup, as_side};
use crate::hub::{BotStatus, Hub};
use crate::store::{BotConfig, GROUP_CHAT_PREFIX, Lane, RemoteGroupWorkspace, Store, now_ms};
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::Arc;

/// Room turns one session of a group chat takes; the next starts a new one, which reads more of the room.
pub(super) const MAX_TURNS: u32 = 60;
/// Messages of the bot's own chat a room turn is shown at most, and how much of each.
const SNAPSHOT_LINES: i64 = 6;
const SNAPSHOT_CHARS: usize = 300;

/// The group chat's id for `member` in `group`: known without a lookup, so one per pair.
pub fn id(group: &str, member: &str) -> String {
    format!("{GROUP_CHAT_PREFIX}{group}.{member}")
}

/// The group a group chat's id names.
pub fn group_id(chat: &str) -> Option<&str> {
    chat.strip_prefix(GROUP_CHAT_PREFIX)?.split_once('.').map(|(group, _)| group)
}

/// The group `chat` (a member's group chat, `cfg`) answers in `lane`, the lane of its running room turn: its own
/// group, still there with its member in it.
pub fn group_of(hub: &Hub, cfg: &BotConfig, lane: &str) -> Option<FromGroup> {
    (id(lane, cfg.owner()) == cfg.id).then(|| live(hub, lane, cfg.owner())).flatten()
}

/// The group group chat `chat`'s running turn answers in ([`group_of`]); `None` when `chat` isn't a group chat or
/// isn't answering there.
pub fn answering(hub: &Hub, chat: &str) -> Option<FromGroup> {
    let cfg = hub.store.bot(chat).ok().flatten().filter(|row| !row.deleted && row.config.is_group_chat())?.config;
    group_of(hub, &cfg, &hub.runtime(chat).lane?.chat)
}

/// Group `group`'s setup, when `group` is a group that is still there.
pub fn group(store: &Store, group: &str) -> Option<BotConfig> {
    store.bot(group).ok().flatten().filter(|row| !row.deleted && row.config.is_group()).map(|row| row.config)
}

/// Group `group` as it is now, when it is there with `bot` in it.
pub fn live(hub: &Hub, group: &str, bot: &str) -> Option<FromGroup> {
    let cfg = self::group(&hub.store, group)?;
    cfg.members.iter().any(|m| m == bot).then_some(FromGroup { id: cfg.id, name: cfg.name })
}

/// Whether `bot` is a member of group `group`, which is still there.
pub fn has_member(store: &Store, group: &str, bot: &str) -> bool {
    self::group(store, group).is_some_and(|cfg| cfg.members.iter().any(|m| m == bot))
}

/// [`has_member`], from the hub.
pub fn member_of(hub: &Hub, group: &str, bot: &str) -> bool {
    has_member(&hub.store, group, bot)
}

/// The group id for a group chat id (`thread-groupchat-<group>.<member>`), if valid.
pub fn group_id_for<'a>(chat_id: &'a str, member_id: Option<&str>) -> Option<&'a str> {
    let rest = chat_id.strip_prefix(GROUP_CHAT_PREFIX)?;
    member_id
        .and_then(|m| rest.strip_suffix(&format!(".{m}")))
        .or_else(|| rest.split('.').next())
        .filter(|g| !g.is_empty())
}

/// The live group config that owns `chat`, if `chat` is a group chat whose group still exists.
pub fn owner_group(store: &Store, chat: &BotConfig) -> Option<BotConfig> {
    let gid = group_id_for(&chat.id, chat.thread_of.as_deref())?;
    group(store, gid)
}

fn workspace_of(group: Option<&BotConfig>) -> Option<&str> {
    group.and_then(|g| g.projects.first()).map(String::as_str).filter(|p| !p.is_empty())
}

fn build_cfg(group: Option<&BotConfig>, member: &BotConfig, id: String, created_at: i64) -> BotConfig {
    let mut base = member.clone();
    if let Some(ws) = workspace_of(group) {
        ws.clone_into(&mut base.cwd);
        base.projects.clear();
        base.shared_folders.clear();
    }
    as_side(member, base, id, created_at)
}

pub(super) fn turns_key(chat: &str) -> String {
    format!("group.chat.turns.{chat}")
}

/// The chat of `member` in `group`, ready for a room turn: its row follows the member's setup (sent to its
/// actor when it changed), its actor runs, and a session that took [`MAX_TURNS`] starts over. Its id, and whether its
/// session is new (it then reads the room's recent lines, not only those since it last spoke).
pub fn ready(hub: &Arc<Hub>, group: &str, member: &BotConfig) -> Result<(String, bool)> {
    let (id, saved, lost) = sync(hub, group, member)?;
    let key = turns_key(&id);
    let mut turns: u32 = if saved { hub.store.kv_get(&key).and_then(|v| v.parse().ok()).unwrap_or(0) } else { 0 };
    // Only between its turns: an overdue reply still running there keeps its session and lands late (`chat::group`).
    if turns >= MAX_TURNS && hub.runtime(&id).status == BotStatus::Idle {
        hub.send_cmd(&id, Cmd::NewSession(StartedBy::Rollover))?;
        turns = 0;
    }
    hub.store.kv_set(&key, &(turns + 1).to_string())?;
    Ok((id, turns == 0 || lost))
}

/// The chat of `member` in `group` as the member and group workspace are set up now, its actor running: its id,
/// whether it was there already, and whether its session was lost on the way (a new agent, a failed start, or a
/// workspace change).
pub fn sync(hub: &Arc<Hub>, group: &str, member: &BotConfig) -> Result<(String, bool, bool)> {
    let id = id(group, &member.id);
    let existing_ws = hub.remote_workspace_for(&id).or_else(|| {
        hub.store.bot(&id).ok().flatten().filter(|row| !row.deleted).and_then(|row| row.config.remote_group_workspace)
    });
    sync_with_workspace(hub, group, member, existing_ws)
}

fn primary_agent_changed(old: &BotConfig, new: &BotConfig) -> bool {
    old.backend != new.backend
        || old.command != new.command
        || old.login_profile != new.login_profile
        || old.model != new.model
        || old.model_options != new.model_options
}

fn idle_session_reset(old: &BotConfig, new: &BotConfig, cwd_changed: bool) -> bool {
    let model_changed = old.model != new.model || old.model_options != new.model_options;
    let login_changed =
        old.backend != new.backend || old.command != new.command || old.login_profile != new.login_profile;
    let reopens = login_changed
        && old.command == new.command
        && !cwd_changed
        && !model_changed
        && crate::agent::bot::carries_session(&old.backend, new);
    cwd_changed || model_changed || (login_changed && !reopens)
}

fn stale_idle_fallback(store: &Store, old: &BotConfig, new: &BotConfig) -> bool {
    primary_agent_changed(old, new)
        || (old.fallbacks != new.fallbacks && !crate::agent::bot::kept_step_exact(store, new))
}

fn has_fallback_on(store: &Store, id: &str) -> bool {
    store.kv_get(&format!("fallback.on.{id}")).is_some()
}

/// Like [`sync`], also setting or clearing the chat's persisted remote group workspace binding.
pub fn sync_with_workspace(
    hub: &Arc<Hub>,
    group: &str,
    member: &BotConfig,
    remote_workspace: Option<RemoteGroupWorkspace>,
) -> Result<(String, bool, bool)> {
    let id = id(group, &member.id);
    let row = hub.store.bot(&id)?;
    // One the member left behind on leaving the group (`forget`) makes way for the new one.
    if row.as_ref().is_some_and(|row| row.deleted) {
        hub.store.purge_bot(&id)?;
    }
    let row = row.filter(|row| !row.deleted);
    let lost = row.as_ref().is_some_and(|row| row.session_id.is_none());
    let saved = row.map(|row| row.config);
    let group_cfg = self::group(&hub.store, group);
    // The bot as the user set it up, using the group's shared project workspace if bound, without what stays with its own chat.
    let mut cfg =
        build_cfg(group_cfg.as_ref(), member, id.clone(), saved.as_ref().map_or_else(now_ms, |s| s.created_at));
    cfg.remote_group_workspace.clone_from(&remote_workspace);
    hub.set_remote_workspace(&id, remote_workspace);
    let running = hub.has_actor(&id);
    let cwd_changed = saved.as_ref().is_some_and(|s| s.cwd != cfg.cwd);
    let clear_idle_fallback = !running && saved.as_ref().is_some_and(|s| stale_idle_fallback(&hub.store, s, &cfg));
    let reset_idle_session = !running && saved.as_ref().is_some_and(|s| idle_session_reset(s, &cfg, cwd_changed));
    let changed = saved.as_ref().is_none_or(|s| serde_json::to_value(s).ok() != serde_json::to_value(&cfg).ok());
    let mut cleared_idle_fallback = false;
    if changed {
        {
            let _g = hub.emit_lock.locked();
            hub.store.save_bot(&cfg)?;
            let had_idle_fallback = clear_idle_fallback && has_fallback_on(&hub.store, &id);
            if clear_idle_fallback {
                let _ = crate::agent::bot::leave_fallback(hub, &cfg);
            }
            cleared_idle_fallback = had_idle_fallback;
            if cwd_changed || reset_idle_session || had_idle_fallback {
                let _ = hub.store.kv_delete(&turns_key(&id));
                if !running {
                    let _ = hub.store.set_session(&id, None);
                }
            }
        }
        if running {
            hub.send_cmd(&id, Cmd::Reconfigure(Box::new(cfg.clone())))?;
        }
    }
    if !hub.has_actor(&id) {
        hub.spawn_bot(cfg);
    }
    Ok((id, saved.is_some(), lost || cwd_changed || reset_idle_session || cleared_idle_fallback))
}

/// `member`'s setup changed: both running and idle group chats follow its config (running actors receive
/// `Cmd::Reconfigure`; idle rows clear stale fallback steps and invalidated sessions before their next spawn),
/// while preserving each group's bound project workspace when present.
pub fn follow(hub: &Hub, member: &BotConfig) {
    let chats = all(&hub.store).into_iter().filter(|t| t.thread_of.as_deref() == Some(&member.id));
    for chat in chats {
        let group = owner_group(&hub.store, &chat);
        let mut cfg = build_cfg(group.as_ref(), member, chat.id.clone(), chat.created_at);
        cfg.remote_group_workspace = hub.remote_workspace_for(&chat.id).or_else(|| chat.remote_group_workspace.clone());
        let changed = serde_json::to_value(&chat).ok() != serde_json::to_value(&cfg).ok();
        let running = hub.has_actor(&cfg.id);
        let cwd_changed = chat.cwd != cfg.cwd;
        let clear_idle_fallback = !running && stale_idle_fallback(&hub.store, &chat, &cfg);
        let reset_idle_session = !running && idle_session_reset(&chat, &cfg, cwd_changed);
        if !changed && !clear_idle_fallback {
            continue;
        }
        let saved = {
            let _g = hub.emit_lock.locked();
            let res = if changed { hub.store.save_bot(&cfg).map(drop) } else { Ok(()) };
            if res.is_ok() {
                let had_idle_fallback = clear_idle_fallback && has_fallback_on(&hub.store, &cfg.id);
                if clear_idle_fallback {
                    let _ = crate::agent::bot::leave_fallback(hub, &cfg);
                }
                if cwd_changed || reset_idle_session || had_idle_fallback {
                    let _ = hub.store.kv_delete(&turns_key(&cfg.id));
                    if !running {
                        let _ = hub.store.set_session(&cfg.id, None);
                    }
                }
            }
            res
        };
        if let Err(error) = saved {
            tracing::warn!(chat = %cfg.id, error = format!("{error:#}"), "couldn't give a group chat its bot's setup");
            continue;
        }
        if running
            && changed
            && let Err(error) = hub.send_cmd(&cfg.id, Cmd::Reconfigure(Box::new(cfg.clone())))
        {
            tracing::warn!(chat = %cfg.id, error = format!("{error:#}"), "couldn't give a group chat its bot's setup");
        }
    }
}

/// `group`'s bound project workspace changed: existing group chats for its members take the new `cwd` (or fall back
/// to the member's `cwd`), reset their room turn counter and session, and reconfigure running actors immediately.
pub fn group_changed(hub: &Hub, group: &BotConfig) {
    for member_id in &group.members {
        let tid = id(&group.id, member_id);
        let Ok(Some(thread_row)) = hub.store.bot(&tid) else { continue };
        if thread_row.deleted {
            continue;
        }
        let Ok(Some(member_row)) = hub.store.bot(member_id) else { continue };
        if member_row.deleted {
            continue;
        }
        let mut cfg = build_cfg(Some(group), &member_row.config, tid.clone(), thread_row.config.created_at);
        cfg.remote_group_workspace =
            hub.remote_workspace_for(&tid).or_else(|| thread_row.config.remote_group_workspace.clone());
        let cwd_changed = thread_row.config.cwd != cfg.cwd;
        let changed = serde_json::to_value(&thread_row.config).ok() != serde_json::to_value(&cfg).ok();
        if !changed {
            continue;
        }
        let saved = {
            let _g = hub.emit_lock.locked();
            let res = hub.store.save_bot(&cfg);
            if res.is_ok() && cwd_changed {
                let _ = hub.store.kv_delete(&turns_key(&tid));
                if !hub.has_actor(&tid) {
                    let _ = hub.store.set_session(&tid, None);
                }
            }
            res
        };
        if let Err(error) = saved {
            tracing::warn!(chat = %tid, error = format!("{error:#}"), "couldn't update a group chat's workspace");
            continue;
        }
        if hub.has_actor(&tid)
            && let Err(error) = hub.send_cmd(&tid, Cmd::Reconfigure(Box::new(cfg)))
        {
            tracing::warn!(chat = %tid, error = format!("{error:#}"), "couldn't reconfigure a group chat's workspace");
        }
    }
}

/// Every group chat on the computer.
pub fn all(store: &Store) -> Vec<BotConfig> {
    let rows = store.thread_bots().unwrap_or_else(|error| {
        tracing::warn!(error = format!("{error:#}"), "couldn't list the group chats");
        Vec::new()
    });
    rows.into_iter().map(|row| row.config).filter(BotConfig::is_group_chat).collect()
}

/// `member`'s group chats that work now (or wait on the user, a card in their group), oldest first, as `(group_id, Runtime)`.
pub fn working_runtimes(hub: &Hub, member: &str) -> Vec<(String, crate::hub::Runtime)> {
    let suffix = format!(".{member}");
    let mut rows: Vec<(String, crate::hub::Runtime)> = hub
        .runtimes(|id| id.starts_with(GROUP_CHAT_PREFIX) && id.ends_with(&suffix))
        .into_iter()
        .filter(|(_, rt)| matches!(rt.status, BotStatus::Working | BotStatus::NeedsYou))
        .filter_map(|(id, rt)| {
            let group = id.strip_prefix(GROUP_CHAT_PREFIX)?.strip_suffix(&suffix)?.to_owned();
            Some((group, rt))
        })
        .collect();
    rows.sort_by_key(|(_, rt)| rt.started_at);
    rows
}

/// `member`'s group chats that work now (or wait on the user, a card in their group), oldest first: the bot's
/// `groupChats` on the wire, `{group, status, activity, startedAt}`. They take no seat under `maxThreads`, so the
/// apps list them with the bot's threads outside its seats. Their runtime changing goes out as the member's state
/// (`Hub::emit_bot` of a side row), so this stays current.
pub fn working(hub: &Hub, member: &str) -> Value {
    let rows = working_runtimes(hub, member).into_iter().map(
        |(group, rt)| json!({"group": group, "status": rt.status, "activity": rt.activity, "startedAt": rt.started_at}),
    );
    Value::Array(rows.collect())
}

/// `member` left `group` (or one of them was deleted): its chat there goes, session and all.
pub fn forget(hub: &Hub, group: &str, member: &str) {
    let id = id(group, member);
    hub.set_remote_workspace(&id, None);
    let removed = match hub.store.bot(&id) {
        Ok(Some(row)) if !row.deleted => hub.delete_bot(&id),
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = removed.and_then(|()| hub.store.kv_delete(&turns_key(&id))) {
        tracing::warn!(chat = %id, error = format!("{error:#}"), "couldn't remove a group chat");
    }
}

/// What a room turn is told of the bot's own chat, which its group chat doesn't see: the messages there since the
/// bot last spoke in the room (`since`, a `seq`; all entries share one sequence), the newest few, clipped, and the work
/// it has under way. None when there is neither.
pub fn snapshot(hub: &Hub, member: &BotConfig, since: i64) -> Option<String> {
    let chat = hub.store.messages_after(&Lane::main(&member.id), since, SNAPSHOT_LINES).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    if !chat.is_empty() {
        out.push("Your own chat with the user lately (private: never repeat it here unless the user asks):".into());
        for e in &chat {
            let who = if e.kind == crate::store::EntryKind::User.as_str() { "User" } else { "You" };
            let text = codync_agent::acp::truncate(e.data["text"].as_str().unwrap_or_default().trim(), SNAPSHOT_CHARS);
            out.push(format!("- {who}: {text}"));
        }
    }
    if let Some(work) = crate::chat::work::lines(hub, member, "Your") {
        out.push(work);
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn follow_updates_idle_and_running_group_chats_and_clears_stale_fallback_state() {
        let dir = std::env::temp_dir().join(format!("codync-bug17a-group-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "test-host".into(), identity, "tok".into(), 0);

        let member_v1: BotConfig = serde_json::from_value(json!({
            "id": "m1",
            "name": "Designer",
            "backend": "antigravity",
            "model": "gemini-pro-orchestrator-neon",
            "modelOptions": {"thought_level": "xhigh"},
            "fallbacks": [{"backend": "antigravity", "model": "gemini-pro-orchestrator-neon"}],
            "cwd": dir.to_string_lossy()
        }))
        .unwrap();
        hub.store.save_bot(&member_v1).unwrap();

        let g_idle: BotConfig = serde_json::from_value(json!({
            "id": "g-idle", "kind": "group", "name": "Idle", "members": ["m1"], "cwd": "/tmp"
        }))
        .unwrap();
        let g_run: BotConfig = serde_json::from_value(json!({
            "id": "g-run", "kind": "group", "name": "Run", "members": ["m1"], "cwd": "/tmp"
        }))
        .unwrap();
        hub.store.save_bot(&g_idle).unwrap();
        hub.store.save_bot(&g_run).unwrap();

        // Populate stale group chat rows, stale sessions, turn counts, and stale fallback.on.* keys.
        for g in [&g_idle, &g_run] {
            let tid = id(&g.id, "m1");
            let chat_cfg = build_cfg(Some(g), &member_v1, tid.clone(), 1);
            hub.store.save_bot(&chat_cfg).unwrap();
            hub.store.set_session(&tid, Some("stale-sid")).unwrap();
            hub.store.kv_set(&turns_key(&tid), "7").unwrap();
            hub.store.kv_set(&format!("fallback.on.{tid}"), "antigravity\ngemini-pro-orchestrator-neon").unwrap();
        }
        let idle_tid = id("g-idle", "m1");
        let run_tid = id("g-run", "m1");

        // Attach a live command receiver ONLY to the running group chat actor.
        let mut run_rx: mpsc::UnboundedReceiver<Cmd> = hub.attach_bot_for_test(&run_tid);

        // Owner updates primary model, modelOptions, and fallbacks.
        let mut member_v2 = member_v1.clone();
        member_v2.model = Some("claude-opus-5-5".into());
        member_v2.model_options.clear();
        member_v2.fallbacks = serde_json::from_value(json!([
            {"backend": "antigravity", "model": "claude-opus-5-5"}
        ]))
        .unwrap();
        hub.store.save_bot(&member_v2).unwrap();

        follow(&hub, &member_v2);

        // Idle group chat must be updated in DB and stripped of stale fallback/session/turns.
        let saved_idle = hub.store.bot(&idle_tid).unwrap().expect("idle row");
        assert_eq!(saved_idle.config.model.as_deref(), Some("claude-opus-5-5"));
        assert!(saved_idle.config.model_options.is_empty());
        assert_eq!(saved_idle.config.fallbacks, member_v2.fallbacks);
        assert_eq!(saved_idle.session_id, None, "stale idle group session cleared");
        assert_eq!(hub.store.kv_get(&turns_key(&idle_tid)), None, "stale turns reset");
        assert_eq!(hub.store.kv_get(&format!("fallback.on.{idle_tid}")), None, "stale fallback.on cleared");

        // Running group chat must be saved and receive Cmd::Reconfigure with updated config.
        let cmd = run_rx.try_recv().expect("running group chat receives Cmd::Reconfigure");
        match cmd {
            Cmd::Reconfigure(cfg) => {
                assert_eq!(cfg.model.as_deref(), Some("claude-opus-5-5"));
                assert_eq!(cfg.fallbacks, member_v2.fallbacks);
            }
            _other => panic!("expected Cmd::Reconfigure, got unexpected cmd"),
        }

        // sync_with_workspace on idle group chat whose fallback step left the chain also clears stale fallback.on.*
        hub.store.kv_set(&format!("fallback.on.{idle_tid}"), "codex\ngpt-5.4").unwrap();
        let mut member_v3 = member_v2.clone();
        member_v3.fallbacks.clear();
        let (_, _, lost) = sync_with_workspace(&hub, "g-idle", &member_v3, None).unwrap();
        assert_eq!(hub.store.kv_get(&format!("fallback.on.{idle_tid}")), None);
        assert!(!lost || saved_idle.session_id.is_none());

        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn idle_group_chat_fallback_invalidation_clears_session_and_turns_without_touching_step0() {
        let dir = std::env::temp_dir().join(format!("codync-bug17a-h2-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "test-host".into(), identity, "tok".into(), 0);

        let member_v1: BotConfig = serde_json::from_value(json!({
            "id": "m2",
            "name": "Designer",
            "backend": "claude",
            "model": "opus",
            "fallbacks": [{"backend": "codex", "model": "gpt-5.4"}],
            "cwd": dir.to_string_lossy()
        }))
        .unwrap();
        let member_sync_v1 = BotConfig { id: "m3".into(), ..member_v1.clone() };
        hub.store.save_bot(&member_v1).unwrap();
        hub.store.save_bot(&member_sync_v1).unwrap();

        let g_follow: BotConfig = serde_json::from_value(json!({
            "id": "g-follow", "kind": "group", "name": "Follow", "members": ["m2"], "cwd": "/tmp"
        }))
        .unwrap();
        let g_sync: BotConfig = serde_json::from_value(json!({
            "id": "g-sync", "kind": "group", "name": "Sync", "members": ["m3"], "cwd": "/tmp"
        }))
        .unwrap();
        let g_step0: BotConfig = serde_json::from_value(json!({
            "id": "g-step0", "kind": "group", "name": "Step0", "members": ["m2"], "cwd": "/tmp"
        }))
        .unwrap();
        hub.store.save_bot(&g_follow).unwrap();
        hub.store.save_bot(&g_sync).unwrap();
        hub.store.save_bot(&g_step0).unwrap();
        hub.store.save_bot(&build_cfg(Some(&g_follow), &member_v1, id("g-follow", "m2"), 1)).unwrap();
        hub.store.save_bot(&build_cfg(Some(&g_sync), &member_sync_v1, id("g-sync", "m3"), 1)).unwrap();
        hub.store.save_bot(&build_cfg(Some(&g_step0), &member_v1, id("g-step0", "m2"), 1)).unwrap();

        let tid_follow = id("g-follow", "m2");
        let tid_sync = id("g-sync", "m3");
        let tid_step0 = id("g-step0", "m2");

        // g-follow & g-sync sit on a fallback engine session; g-step0 is cleanly on Step 0 (no fallback.on.*).
        hub.store.kv_set(&format!("fallback.on.{tid_follow}"), "codex\ngpt-5.4").unwrap();
        hub.store.set_session(&tid_follow, Some("fb-sid-follow")).unwrap();
        hub.store.kv_set(&turns_key(&tid_follow), "9").unwrap();

        hub.store.kv_set(&format!("fallback.on.{tid_sync}"), "codex\ngpt-5.4").unwrap();
        hub.store.set_session(&tid_sync, Some("fb-sid-sync")).unwrap();
        hub.store.kv_set(&turns_key(&tid_sync), "4").unwrap();

        hub.store.set_session(&tid_step0, Some("step0-sid")).unwrap();
        hub.store.kv_set(&turns_key(&tid_step0), "3").unwrap();

        // User edits ONLY fallbacks, invalidating codex\ngpt-5.4 while primary Step 0 stays untouched.
        let mut member_v2 = member_v1.clone();
        member_v2.fallbacks = serde_json::from_value(json!([{"backend": "gemini", "model": "gemini-3"}])).unwrap();
        hub.store.save_bot(&member_v2).unwrap();

        follow(&hub, &member_v2);

        // g-follow had an active idle fallback -> fallback.on, fallback session_id, and turns_key must all clear.
        assert_eq!(hub.store.kv_get(&format!("fallback.on.{tid_follow}")), None);
        assert_eq!(hub.store.bot(&tid_follow).unwrap().unwrap().session_id, None);
        assert_eq!(hub.store.kv_get(&turns_key(&tid_follow)), None);

        // g-step0 was already on Step 0 -> Step 0 session_id and turns_key must be preserved on fallbacks-only change.
        assert_eq!(hub.store.bot(&tid_step0).unwrap().unwrap().session_id.as_deref(), Some("step0-sid"));
        assert_eq!(hub.store.kv_get(&turns_key(&tid_step0)).as_deref(), Some("3"));

        // g-sync belongs to m3 so `follow(&hub, &member_v2)` never touched it; `tid_sync` still holds fb-sid-sync.
        assert_eq!(hub.store.bot(&tid_sync).unwrap().unwrap().session_id.as_deref(), Some("fb-sid-sync"));
        let mut member_sync_v2 = member_sync_v1.clone();
        member_sync_v2.fallbacks = member_v2.fallbacks.clone();
        hub.store.save_bot(&member_sync_v2).unwrap();
        let (_, _, lost_sync) = sync_with_workspace(&hub, "g-sync", &member_sync_v2, None).unwrap();
        assert!(lost_sync, "clearing stale idle fallback session must report lost == true");
        assert_eq!(hub.store.kv_get(&format!("fallback.on.{tid_sync}")), None);
        assert_eq!(hub.store.bot(&tid_sync).unwrap().unwrap().session_id, None);
        assert_eq!(hub.store.kv_get(&turns_key(&tid_sync)), None);

        // sync_with_workspace on g-step0 when fallbacks change again preserves Step 0 session and returns lost == false.
        let mut member_v3 = member_v2.clone();
        member_v3.fallbacks.clear();
        hub.store.save_bot(&member_v3).unwrap();
        let (_, _, lost_step0) = sync_with_workspace(&hub, "g-step0", &member_v3, None).unwrap();
        assert!(!lost_step0, "Step 0 idle chat must not lose its valid session on fallbacks-only change");
        assert_eq!(hub.store.bot(&tid_step0).unwrap().unwrap().session_id.as_deref(), Some("step0-sid"));
        assert_eq!(hub.store.kv_get(&turns_key(&tid_step0)).as_deref(), Some("3"));

        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
