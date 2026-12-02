//! A member's reply thread in a group: the bot answering that one group, so the room never waits on the bot's own
//! chat and the chat never waits on the room. One per (member, group), with its own actor, agent process and session,
//! kept across room turns so it remembers the room, and started over after [`MAX_TURNS`] of them. It is a thread bot
//! (`BotConfig::is_room`) outside the bot's box: no task, no seat under `maxThreads`, no report. It carries the bot's
//! instructions and memory, and since it doesn't see the bot's chat, each room turn shows it what was said there
//! lately and the work the bot has under way ([`snapshot`]).

use crate::LockExt;
use crate::agent::bot::Cmd;
use crate::chat::work::as_thread;
use crate::hub::Hub;
use crate::store::{BotConfig, Lane, ROOM_PREFIX, Store, now_ms};
use anyhow::Result;
use std::sync::Arc;

/// Room turns one session of a reply thread takes; the next starts a new one, which reads more of the room.
pub(super) const MAX_TURNS: u32 = 60;
/// Messages of the bot's own chat a room turn is shown at most, and how much of each.
const SNAPSHOT_LINES: i64 = 6;
const SNAPSHOT_CHARS: usize = 300;

/// The reply thread's id for `member` in `group`: known without a lookup, so one thread per pair.
pub fn id(group: &str, member: &str) -> String {
    format!("{ROOM_PREFIX}{group}.{member}")
}

pub(super) fn turns_key(thread: &str) -> String {
    format!("room.turns.{thread}")
}

/// The group id for a group reply thread id (`thread-room-<group>.<member>`), if valid.
pub fn group_id<'a>(thread_id: &'a str, member_id: Option<&str>) -> Option<&'a str> {
    let rest = thread_id.strip_prefix(ROOM_PREFIX)?;
    member_id
        .and_then(|m| rest.strip_suffix(&format!(".{m}")))
        .or_else(|| rest.split('.').next())
        .filter(|g| !g.is_empty())
}

/// The live group config that owns `thread`, if `thread` is a group reply thread whose group still exists.
pub fn group_of(store: &Store, thread: &BotConfig) -> Option<BotConfig> {
    let gid = group_id(&thread.id, thread.thread_of.as_deref())?;
    store.bot(gid).ok().flatten().filter(|row| !row.deleted && row.config.is_group()).map(|row| row.config)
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
    as_thread(member, base, id, created_at)
}

/// The reply thread of `member` in `group`, ready for a room turn: its row follows the member's setup (sent to its
/// actor when it changed), its actor runs, and a session that took [`MAX_TURNS`] starts over. Its id, and whether its
/// session is new (it then reads the room's recent lines, not only those since it last spoke).
pub fn ready(hub: &Arc<Hub>, group: &str, member: &BotConfig) -> Result<(String, bool)> {
    let (id, saved, lost) = sync(hub, group, member)?;
    let key = turns_key(&id);
    let mut turns: u32 = if saved { hub.store.kv_get(&key).and_then(|v| v.parse().ok()).unwrap_or(0) } else { 0 };
    // Only between its turns: an overdue reply still running there keeps its session and lands late (`chat::group`).
    if turns >= MAX_TURNS && hub.runtime(&id).status == crate::hub::BotStatus::Idle {
        hub.send_cmd(&id, Cmd::NewSession)?;
        turns = 0;
    }
    hub.store.kv_set(&key, &(turns + 1).to_string())?;
    Ok((id, turns == 0 || lost))
}

/// The reply thread of `member` in `group` as the member and group workspace are set up now, its actor running:
/// its id, whether it was there already, and whether its session was lost on the way (a new agent, a failed start,
/// or a workspace change).
pub fn sync(hub: &Arc<Hub>, group: &str, member: &BotConfig) -> Result<(String, bool, bool)> {
    let id = id(group, &member.id);
    let existing_ws = hub.remote_workspace_for(&id).or_else(|| {
        hub.store.bot(&id).ok().flatten().filter(|row| !row.deleted).and_then(|row| row.config.remote_group_workspace)
    });
    sync_with_workspace(hub, group, member, existing_ws)
}

/// Like [`sync`], also setting or clearing the thread's persisted remote group workspace binding.
pub fn sync_with_workspace(
    hub: &Arc<Hub>,
    group: &str,
    member: &BotConfig,
    remote_workspace: Option<crate::store::RemoteGroupWorkspace>,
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
    let group_cfg = hub.store.bot(group)?.filter(|r| !r.deleted && r.config.is_group()).map(|r| r.config);
    // The bot as the user set it up, using the group's shared project workspace if bound, without what stays with its chat.
    let mut cfg =
        build_cfg(group_cfg.as_ref(), member, id.clone(), saved.as_ref().map_or_else(now_ms, |s| s.created_at));
    cfg.remote_group_workspace.clone_from(&remote_workspace);
    hub.set_remote_workspace(&id, remote_workspace);
    let cwd_changed = saved.as_ref().is_some_and(|s| s.cwd != cfg.cwd);
    let changed = saved.as_ref().is_none_or(|s| serde_json::to_value(s).ok() != serde_json::to_value(&cfg).ok());
    if changed {
        {
            let _g = hub.emit_lock.locked();
            hub.store.save_bot(&cfg)?;
            if cwd_changed {
                let _ = hub.store.kv_delete(&turns_key(&id));
                if !hub.has_actor(&id) {
                    let _ = hub.store.set_session(&id, None);
                }
            }
        }
        if hub.has_actor(&id) {
            hub.send_cmd(&id, Cmd::Reconfigure(Box::new(cfg.clone())))?;
        }
    }
    if !hub.has_actor(&id) {
        hub.spawn_bot(cfg);
    }
    Ok((id, saved.is_some(), lost || cwd_changed))
}

/// `member`'s setup changed: its reply threads that run take it now (an approval turned to Ask holds at once), not
/// at their next room turn, while preserving each group's bound project workspace when present.
pub fn follow(hub: &Hub, member: &BotConfig) {
    let running =
        all(&hub.store).into_iter().filter(|t| t.thread_of.as_deref() == Some(&member.id) && hub.has_actor(&t.id));
    for thread in running {
        let group = group_of(&hub.store, &thread);
        let mut cfg = build_cfg(group.as_ref(), member, thread.id.clone(), thread.created_at);
        cfg.remote_group_workspace = hub.remote_workspace_for(&thread.id).or(thread.remote_group_workspace);
        let cwd_changed = thread.cwd != cfg.cwd;
        let saved = {
            let _g = hub.emit_lock.locked();
            let res = hub.store.save_bot(&cfg);
            if res.is_ok() && cwd_changed {
                let _ = hub.store.kv_delete(&turns_key(&cfg.id));
            }
            res
        };
        if let Err(error) = saved.and_then(|_| hub.send_cmd(&cfg.id, Cmd::Reconfigure(Box::new(cfg.clone())))) {
            tracing::warn!(thread = %cfg.id, error = format!("{error:#}"), "couldn't give a group reply thread its bot's setup");
        }
    }
}

/// `group`'s bound project workspace changed: existing reply threads for its members take the new `cwd` (or fall back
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
        let cfg = build_cfg(Some(group), &member_row.config, tid.clone(), thread_row.config.created_at);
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
            tracing::warn!(thread = %tid, error = format!("{error:#}"), "couldn't update a group reply thread's workspace");
            continue;
        }
        if hub.has_actor(&tid)
            && let Err(error) = hub.send_cmd(&tid, Cmd::Reconfigure(Box::new(cfg)))
        {
            tracing::warn!(thread = %tid, error = format!("{error:#}"), "couldn't reconfigure a group reply thread's workspace");
        }
    }
}

/// Every group reply thread on the computer.
pub fn all(store: &Store) -> Vec<BotConfig> {
    let rows = store.thread_bots().unwrap_or_else(|error| {
        tracing::warn!(error = format!("{error:#}"), "couldn't list the group reply threads");
        Vec::new()
    });
    rows.into_iter().map(|row| row.config).filter(BotConfig::is_room).collect()
}

/// `member` left `group` (or one of them was deleted): its reply thread there goes, session and all.
pub fn forget(hub: &Hub, group: &str, member: &str) {
    let id = id(group, member);
    hub.set_remote_workspace(&id, None);
    let removed = match hub.store.bot(&id) {
        Ok(Some(row)) if !row.deleted => hub.delete_bot(&id),
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = removed.and_then(|()| hub.store.kv_delete(&turns_key(&id))) {
        tracing::warn!(thread = %id, error = format!("{error:#}"), "couldn't remove a group reply thread");
    }
}

/// What a room turn is told of the bot's own chat, which its reply thread doesn't see: the messages there since the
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
