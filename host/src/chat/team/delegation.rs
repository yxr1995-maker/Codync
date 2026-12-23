//! Group-originated task delegation. Its ledger, execution and return path never enter a pair conversation.
//! Network traffic uses a separate, advertised endpoint: an old host cannot silently treat it as private mail.

#[cfg(test)]
mod tests;
mod transport;

use crate::analytics::{self, Event};
use crate::chat::group::chats;
use crate::chat::work::group_origin_for_task_thread;
use crate::hub::Hub;
use crate::network::Recipient;
use crate::prompt::{Element, Tag};
use crate::store::{BotConfig, EntryKind, Lane, now_ms};
use anyhow::{Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) use transport::{endpoint, is_endpoint, take};
const PREFIX: &str = "group.delegation.";
const MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReturnAddress {
    group: String,
    member: String,
    /// Only membership changes invalidate it; reading the room must not discard a result.
    membership_rev: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Back {
    Group { address: ReturnAddress },
    Remote { network: String, computer: String, sender: String, recipient: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Target {
    Local { bot: String },
    Remote { network: String, computer: String, agent: String, sender: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Phase {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl Phase {
    pub(crate) fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    id: String,
    back: Back,
    target: Target,
    brief: String,
    phase: Phase,
    result: Option<String>,
    created_at: i64,
    /// Receipt delivery is retried after a crash. It never authorizes a different return address.
    delivered: bool,
}

fn key(id: &str) -> String {
    format!("{PREFIX}{id}")
}

fn load(hub: &Hub, id: &str) -> Result<Option<Record>> {
    hub.store.kv_read(&key(id))?.map(|raw| serde_json::from_str(&raw).map_err(Into::into)).transpose()
}

/// Claim one ledger transition without racing completion, cancellation or a retry.
fn change(hub: &Hub, id: &str, edit: impl Fn(&mut Record) -> bool) -> Result<Option<Record>> {
    loop {
        let Some(old) = hub.store.kv_read(&key(id))? else { return Ok(None) };
        let mut row: Record = serde_json::from_str(&old)?;
        if !edit(&mut row) {
            return Ok(None);
        }
        if hub.store.kv_replace(&key(id), &old, &serde_json::to_string(&row)?)? {
            return Ok(Some(row));
        }
    }
}

#[cfg(test)]
fn save_new(hub: &Hub, row: &Record) -> Result<bool> {
    hub.store.with_immediate(|tx| {
        Ok(tx
            .execute("INSERT OR IGNORE INTO kv (k, v) VALUES (?1, ?2)", (key(&row.id), serde_json::to_string(row)?))?
            == 1)
    })
}

fn admit(hub: &Hub, row: &Record, limit: Option<usize>) -> Result<()> {
    let Back::Group { address } = &row.back else { bail!("group admission needs a public return address") };
    hub.store.with_immediate(|tx| {
        let mut query = tx.prepare("SELECT v FROM kv WHERE substr(k, 1, length(?1)) = ?1")?;
        let rows = query.query_map([PREFIX], |r| r.get::<_, String>(0))?;
        let mut active = 0;
        for raw in rows {
            let existing: Record = serde_json::from_str(&raw?)?;
            if !existing.phase.terminal()
                && matches!(&existing.back, Back::Group { address: back } if back.member == address.member)
            {
                active += 1;
            }
        }
        ensure!(limit.is_none_or(|limit| active < limit), "too many group delegations are still waiting");
        ensure!(
            tx.execute("INSERT OR IGNORE INTO kv(k, v) VALUES (?1, ?2)", (key(&row.id), serde_json::to_string(row)?))?
                == 1,
            "request identity already exists"
        );
        Ok(())
    })
}

const GROUP_ONLY: &str = "message_bot isn't available in a group chat: @-mention the room's members instead";

/// Identify the room independently of live membership. A missing room is not a private chat.
fn group_origin(hub: &Hub, turn: &str) -> Result<Option<String>> {
    let lane = hub.runtime(turn).lane.filter(|lane| lane.chat != turn);
    let origin = if crate::store::is_group_chat_id(turn) {
        Some(chats::group_id(turn).ok_or_else(|| anyhow!(GROUP_ONLY))?.to_owned())
    } else {
        match hub.store.bot(turn)? {
            Some(row) if row.deleted => bail!("group actor was deleted"),
            Some(row) if row.config.in_box() => group_origin_for_task_thread(&hub.store, &row.config)?,
            None if crate::store::is_side_id(turn) => bail!("thread is parked or was deleted"),
            _ => None,
        }
    };
    if let (Some(id), Some(lane)) = (&origin, &lane) {
        ensure!(*id == lane.chat, GROUP_ONLY);
    }
    // Established pair conversations have group-shaped actors and tasks, but keep their private reply route.
    Ok(origin.or_else(|| lane.map(|lane| lane.chat)).filter(|id| super::conversation::get(&hub.store, id).is_none()))
}

pub(super) fn is_group_turn(hub: &Hub, turn: &str) -> bool {
    // A lookup error blocks every private sink, including calls that bypass the asynchronous dispatcher.
    !matches!(group_origin(hub, turn), Ok(None))
}

/// The first refusal ends the tool call; only a successful owner check can reach dispatch for revalidation.
pub(crate) fn authorize(hub: &Hub, turn: &str, member: &str) -> Result<BotConfig> {
    authorized_group(hub, turn, member).inspect_err(|_| track(hub, "refused", "none", "authority"))
}

fn authorized_group(hub: &Hub, turn: &str, member: &str) -> Result<BotConfig> {
    let id = group_origin(hub, turn)?.ok_or_else(|| anyhow!(GROUP_ONLY))?;
    let actor =
        hub.store.bot(turn)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("{GROUP_ONLY}; group actor was deleted"))?;
    ensure!(actor.config.owner() == member, "group actor does not belong to this caller");
    let group = chats::group(&hub.store, &id).ok_or_else(|| anyhow!("group was deleted"))?;
    ensure!(group.conversation.is_none(), GROUP_ONLY);
    ensure!(group.members.iter().any(|m| m == member), "group actor is no longer a member");
    let admin = crate::api::group_meta::record(hub, &id)?.admin_id;
    let valid_admin = !admin.is_empty() && group.members.contains(&admin);
    let allowed = if valid_admin { admin == member } else { super::visible_bot(hub, member)?.lead };
    ensure!(
        allowed,
        "only this group's valid administrator (or a member who is the lead bot when no admin is set) may delegate outside the group; use a public @-mention for room members"
    );
    // Encoded ids and historical task records can block private mail, but never grant a new delegation.
    if actor.config.is_group_chat() {
        ensure!(chats::answering(hub, turn).is_some_and(|room| room.id == id), GROUP_ONLY);
    } else {
        ensure!(crate::chat::work::group_for_task_thread(&hub.store, turn).as_ref() == Some(&id), GROUP_ONLY);
    }
    Ok(group)
}

fn same_target(a: &Recipient, b: &Recipient) -> bool {
    match (a, b) {
        (Recipient::Here(a), Recipient::Here(b)) => a == b,
        (Recipient::There(a), Recipient::There(b)) => a.network == b.network && a.address == b.address,
        _ => false,
    }
}

fn canonical_recipient(hub: &Hub, to: &str) -> Result<Recipient> {
    match hub.network.recipient(to)? {
        Recipient::Here(id) => {
            let (handle, _) = crate::network::split_address(&id);
            Ok(Recipient::Here(hub.network.bot_for(handle).unwrap_or(id)))
        }
        remote @ Recipient::There(_) => Ok(remote),
    }
}

fn resolve(hub: &Hub, group: &BotConfig, to: &str, source: &str) -> Result<Target> {
    let target = canonical_recipient(hub, to)?;
    if group
        .members
        .iter()
        .any(|m| m == to || canonical_recipient(hub, m).is_ok_and(|member| same_target(&target, &member)))
    {
        track(hub, "refused", "none", "same_group");
        bail!("this bot is already in the current group: use a public @-mention instead; nothing was sent");
    }
    match target {
        Recipient::Here(bot) => {
            super::recipient_bot(hub, &bot).map_err(|_| anyhow!("group delegation targets Codync bots only"))?;
            Ok(Target::Local { bot })
        }
        Recipient::There(target) => transport::resolve(hub, &target, source),
    }
}

pub(crate) async fn call(hub: &Arc<Hub>, from: &str, turn: &str, args: &Value) -> Result<Value> {
    authorize(hub, turn, from)?;
    let (to, brief) = super::message_args(args)?;
    super::check_message(brief)?;
    hub.ceilings.check_tool(turn, "message_bot")?;
    ensure!(!hub.ceilings.carried(turn).is_ceiling(), "outside-sourced group turns cannot delegate");
    ensure!(args["replyTo"].is_null(), "a group delegation is a new task, not a private reply");
    ensure!(super::parse_max_relay_depth(args)?.unwrap_or(0) == 0, "group delegation is single-hop only");
    let room = group_origin(hub, turn)?.ok_or_else(|| anyhow!("group turn ended"))?;
    let group = hub.store.bot(&room)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("group was deleted"))?;
    let target = resolve(hub, &group.config, to, from)?;
    let source = super::visible_bot(hub, from)?;
    let limit = source.limits.count(crate::store::LimitKey::WaitingRequests);
    let membership_rev =
        hub.store.group_membership_rev(&room)?.ok_or_else(|| anyhow!("group membership generation is unavailable"))?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let row = Record {
        id: id.clone(),
        back: Back::Group { address: ReturnAddress { group: room.clone(), member: from.into(), membership_rev } },
        target,
        brief: brief.into(),
        phase: Phase::Queued,
        result: None,
        created_at: now_ms(),
        delivered: false,
    };
    admit(hub, &row, limit)?;
    publish(hub, &row)?;
    track(hub, "queued", route(&row), "none");
    start(hub, row).await?;
    Ok(json!({"requestId": id, "status": "queued", "return_address": {"groupId": room},
        "note": "Queued as an isolated, single-hop task. Status and result return only to this group; no private conversation is opened."}))
}

fn route(row: &Record) -> &'static str {
    if matches!(row.target, Target::Remote { .. }) || matches!(row.back, Back::Remote { .. }) {
        "remote"
    } else {
        "local"
    }
}

fn track(hub: &Hub, outcome: &str, route: &str, reason: &str) {
    analytics::capture(
        hub,
        Event::GroupDelegation,
        json!({"outcome": outcome, "route": route, "reason": reason}).as_object().cloned().unwrap_or_default(),
    );
}

fn live_return(hub: &Hub, address: &ReturnAddress) -> Result<bool> {
    let generation = hub.store.group_membership_rev(&address.group)?;
    Ok(hub.store.bot(&address.group)?.is_some_and(|r| {
        !r.deleted
            && r.config.is_group()
            && generation == Some(address.membership_rev)
            && r.config.members.contains(&address.member)
    }))
}

fn publish(hub: &Hub, row: &Record) -> Result<()> {
    let Back::Group { address } = &row.back else { return Ok(()) };
    if !live_return(hub, address)? {
        track(hub, "dropped", route(row), "origin_changed");
        return Ok(());
    }
    // Plain notices render in every client and do not wake a room turn or trigger private news/link generation.
    let phase = serde_json::to_value(row.phase)?;
    let text = row.result.as_ref().map_or_else(
        || format!("Group delegation: {}.", phase.as_str().unwrap_or_default()),
        |r| format!("Group delegation: {}.\n\n{r}", phase.as_str().unwrap_or_default()),
    );
    hub.add_entry_once(
        &format!("group-delegation-{}-{}", row.id, phase.as_str().unwrap_or_default()),
        &Lane::main(&address.group),
        EntryKind::Notice,
        hub.store.max_turn(&address.group),
        &json!({"text": text, "style": if row.phase == Phase::Failed { "error" } else { "info" },
            "groupDelegation": {"requestId": row.id, "status": phase}, "final": true}),
    )?;
    Ok(())
}

fn prompt(brief: &str) -> String {
    Element::new(Tag::BotRequest)
        .ours("Do this self-contained, single-hop task. You have a fresh session, no tools, no project files, no private-chat or group history, no memory and no Codync connectors. Do not claim to have read or changed files, or contact other bots. Return your result in your final answer; it goes only to the originating group. The brief must contain all information needed to answer.")
        .data(brief).to_string()
}

fn finish(hub: &Hub, id: &str, phase: Phase, result: &str) -> Result<bool> {
    let text = codync_agent::acp::truncate(result, super::MAX_REPLY_BYTES);
    if let Some(row) = change(hub, id, |row| {
        if row.phase.terminal() {
            return false;
        }
        row.phase = phase;
        row.result = Some(text.clone());
        true
    })? {
        publish(hub, &row)?;
        track(
            hub,
            match phase {
                Phase::Completed => "completed",
                Phase::Cancelled => "cancelled",
                _ => "failed",
            },
            route(&row),
            if phase == Phase::Failed { "execution" } else { "none" },
        );
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Acknowledges a duplicate terminal response (or cancel delivery) without changing its stored result.
fn mark_delivered(hub: &Hub, id: &str, expected_phase: Phase) -> Result<bool> {
    Ok(change(hub, id, |row| {
        if row.phase != expected_phase || row.delivered {
            return false;
        }
        row.delivered = true;
        true
    })?
    .is_some())
}

fn cancel_pending(row: &Record) -> bool {
    row.phase == Phase::Cancelled && !row.delivered && matches!(row.target, Target::Remote { .. })
}

fn records(hub: &Hub) -> Result<Vec<Record>> {
    hub.store
        .kv_prefix(PREFIX)
        .into_iter()
        .map(|k| {
            let raw = hub.store.kv_read(&k)?.ok_or_else(|| anyhow!("delegation ledger disappeared"))?;
            serde_json::from_str(&raw).map_err(Into::into)
        })
        .collect()
}

async fn start(hub: &Arc<Hub>, row: Record) -> Result<()> {
    match &row.target {
        Target::Remote { .. } => transport::send_request(hub, &row).await,
        Target::Local { bot } => {
            let Ok(cfg) = super::visible_bot(hub, bot) else {
                finish(hub, &row.id, Phase::Failed, "The recipient is no longer available.")?;
                return Ok(());
            };
            let Some(row) = change(hub, &row.id, |r| {
                if r.phase != Phase::Queued {
                    return false;
                }
                r.phase = Phase::Running;
                true
            })?
            else {
                return Ok(());
            };
            publish(hub, &row)?;
            let hub = hub.clone();
            tokio::spawn(async move {
                let result = crate::chat::oneshot::delegation(&hub, &cfg, &prompt(&row.brief), &row.id).await;
                let (phase, text) = match result {
                    Ok(text) if !text.trim().is_empty() => (Phase::Completed, text),
                    Ok(_) => (Phase::Failed, "The recipient finished without a text reply.".into()),
                    Err(error) => {
                        tracing::warn!(error = format!("{error:#}"), "isolated group delegation failed");
                        (
                            Phase::Failed,
                            "The isolated task failed or was interrupted; partial work may have happened.".into(),
                        )
                    }
                };
                let changed = finish(&hub, &row.id, phase, &text);
                if let Err(error) = changed {
                    tracing::error!(error = format!("{error:#}"), "couldn't persist group delegation result");
                }
            });
            Ok(())
        }
    }
}

pub(crate) fn stopped(hub: &Hub, id: &str) -> bool {
    load(hub, id).ok().flatten().is_none_or(|r| r.phase.terminal()) || hub.routines.stopping()
}

pub(crate) async fn cancel(hub: &Arc<Hub>, from: &str, turn: &str, id: &str) -> Result<Option<Value>> {
    let Some(row) = load(hub, id)? else { return Ok(None) };
    let Back::Group { address } = &row.back else { bail!("this request belongs to another computer") };
    ensure!(address.member == from, "this delegation belongs to another sender");
    ensure!(is_group_turn(hub, turn), "cancel this delegation publicly in its originating group");
    authorize(hub, turn, from)?;
    ensure!(
        group_origin(hub, turn)?.is_some_and(|group| group == address.group),
        "this delegation belongs to another group"
    );
    ensure!(live_return(hub, address)?, "the originating group membership changed");
    let changed = finish(hub, id, Phase::Cancelled, "Cancelled. Partial work may have happened.")?;
    let row = load(hub, id)?.ok_or_else(|| anyhow!("delegation disappeared"))?;
    if row.phase == Phase::Cancelled {
        if matches!(row.target, Target::Local { .. }) && changed {
            crate::chat::oneshot::stop_delegation(id).await;
        }
        if matches!(row.target, Target::Remote { .. }) && changed {
            transport::send_cancel(hub, &row).await?;
        }
    }
    Ok(Some(json!({"requestId": id, "status": serde_json::to_value(row.phase)?})))
}

/// No local task is replayed after a crash: it may already have changed files. Remote requests retain their address.
pub(crate) fn restore(hub: &Hub) -> Result<()> {
    for row in records(hub)? {
        if !row.phase.terminal() && matches!(row.target, Target::Local { .. }) {
            let changed = finish(hub, &row.id, Phase::Failed, "Host restarted; partial work may have happened.")?;
            if changed {
                let request_id = row.id.clone();
                tokio::spawn(async move {
                    crate::chat::oneshot::stop_delegation(&request_id).await;
                });
            }
        } else {
            publish(hub, &row)?;
        }
    }
    Ok(())
}

pub(crate) async fn pump(hub: &Arc<Hub>) -> Result<()> {
    for row in records(hub)? {
        if !row.phase.terminal() && now_ms() - row.created_at > MAX_AGE_MS {
            let changed = finish(hub, &row.id, Phase::Failed, "No answer before the delegation expired.")?;
            if changed && matches!(row.target, Target::Local { .. }) {
                let request_id = row.id.clone();
                tokio::spawn(async move {
                    crate::chat::oneshot::stop_delegation(&request_id).await;
                });
            }
        } else if cancel_pending(&row) {
            transport::send_cancel(hub, &row).await?;
        } else if !row.phase.terminal() && matches!(row.target, Target::Remote { .. }) {
            transport::send_request(hub, &row).await?;
        }
        if let Some(current) = load(hub, &row.id)? {
            publish(hub, &current)?;
            transport::send_result(hub, &current).await?;
        }
    }
    Ok(())
}
