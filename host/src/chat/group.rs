//! Group chats (Grok Bot's design): several bots and the user in one conversation.
//!
//! A group is a roster row (`BotKind::Group`) with a member list and its own
//! transcript, but no agent. When the user writes, the group runs a *room turn*:
//! rounds (up to [`MAX_SAFETY_CEILING`], or the group's `limits.groupRounds` when set) in which eligible members
//! answer concurrently (bounded by the computer's CPU/RAM and live memory pressure), each in its chat for the group
//! ([`chats`]), away from its own chat, told
//! what was said since it last spoke. In the first round everyone answers unless
//! the user @-mentions someone; later rounds only ask the members another member
//! @-mentioned and who haven't spoken or been asked since. A member with nothing
//! to add says `(pass)`, and a round where nobody speaks ends the turn. A newer
//! message in the same lane (or Stop) moves the lane's epoch, which ends a running
//! room turn before its next speaker. A member's answer the room turn stopped
//! waiting for (overdue) gets a late room turn for who it @-mentions ([`rooms`]). A member also speaks up by itself
//! when the report of a task it started there, or a follow-up it set there, comes back ([`speak`]).
//! An L2 `on_group_turn` Fuse trips the room (Notice + analytics) until the user
//! writes again or Stop; Fail-open keeps collaboration under the absolute ceiling.
//!
//! Two bots' conversation (`chat::team::conversation`) is a group too: the user's room turn is one round (the bots
//! don't call each other by @-mention there), and a request from one wakes only the other.

pub mod chats;
#[cfg(test)]
mod concurrency;
mod intake;
mod prompt_state;
mod rooms;
mod route;
pub mod speak;
mod summary;
pub mod work;

use crate::agent::bot::{Cmd, NoticeStyle};
use crate::analytics::{self, Event};
use crate::api::group_meta::{ReplyPolicy, stored as stored_meta};
use crate::hub::Hub;
use crate::prompt::{Element, Tag};
use crate::remote::push::{self, AlertKind, AlertSource};
use crate::store::{BotConfig, BotKind, Entry, EntryKind, Lane, LimitKey, RemoteWorkspaceAccess, Store};
use anyhow::{Result, anyhow, bail};
use codync_network::Access;
pub use rooms::Rooms;
#[cfg(test)]
use rooms::Turn;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::task::JoinSet;

/// Absolute safety ceiling on room rounds / replies per user trigger (host hard floor when L2
/// watchdog is absent, disabled, timed out, or Degraded — never the abandoned 12-turn hard fuse).
pub(crate) const MAX_SAFETY_CEILING: usize = 50;
/// A member's turn that runs longer counts as a pass (a test shortens it: `Rooms::set_member_timeout`).
const MEMBER_TIMEOUT: Duration = Duration::from_mins(10);
/// Room lines a member is shown per turn.
const HISTORY_LINES: i64 = 24;
/// A bot's line in another member's prompt is clipped (the user's never is).
const LINE_CHARS: usize = 2000;
/// Truncation for desensitized hook meta (recent utterances / user goal).
const HOOK_META_CHARS: usize = 280;
const HOOK_META_RECENT: usize = 12;
const PASS: &str = "(pass)";
const BRACKET_PASS: &str = "[pass]";
const PASS_TOKENS: [&str; 2] = [PASS, BRACKET_PASS];
/// Edge wrapping/punctuation tolerated around a standalone silent pass marker in [`is_pass`].
const PASS_EDGE: &[char] = &['"', '\'', '*', '.', '。'];
const WATCHDOG_PAUSE_NOTICE: &str = "⚠️ [Watchdog] 群聊检测到无意义循环或协作停滞，已自动暂停。发送新消息即可恢复。";
const BUILTIN_REPEAT_WINDOW: usize = 3;
const BUILTIN_REPEAT_SIMILARITY: f64 = 0.85;
const BUILTIN_PINGPONG_WINDOW: usize = 6;

/// `Letter::meta` key carrying remote group turn and workspace sync metadata.
pub const GROUP_META_KEY: &str = "codyncGroup";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RemoteGroupKind {
    Turn,
    WorkspaceSync,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteGroupMeta {
    pub kind: RemoteGroupKind,
    pub group_id: String,
    pub group_name: String,
    pub host_computer: String,
    pub remote_workspace_access: RemoteWorkspaceAccess,
    pub workspace_bound: bool,
    #[serde(default)]
    pub revoked: bool,
}

/// Validates a group id received over `codyncGroup` so it cannot contain path separators or `@`.
pub(crate) fn valid_group_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && !id.chars().any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '.' | '@' | '\0'))
}

#[derive(Clone)]
enum MemberKind {
    Local(Box<BotConfig>),
    Remote { address: codync_network::Address, target: Option<crate::network::Target> },
}

#[derive(Clone)]
pub(crate) struct GroupMember {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) skills: Vec<String>,
    pub(crate) lead: bool,
    kind: MemberKind,
}

impl GroupMember {
    #[cfg(test)]
    fn local(cfg: BotConfig) -> Self {
        Self {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            description: cfg.description.clone(),
            skills: cfg.skills.clone(),
            lead: cfg.lead,
            kind: MemberKind::Local(Box::new(cfg)),
        }
    }
}

/// What a member's turn in a room is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TurnKind {
    /// It answers the room.
    Room,
    /// It tells the room how tasks it started there went ([`speak`]).
    Report,
    /// A follow-up it set there came due ([`speak`]).
    FollowUp,
    /// It answers a member that spoke up by itself and @-mentioned it ([`speak`]).
    Mentioned,
    /// It takes up a request its conversation's other side sent.
    Request,
    /// It reads the reply to a request it sent from there.
    Reply,
    /// It answers a thread it started there (`ask_chat`).
    Question,
    /// It relays an answer from a thread to the group that owns its task.
    QuestionReply,
}

impl TurnKind {
    /// Whether only this turn delivers what it carries (a request, a reply, a thread's question): it runs however
    /// long it waited, where a room's or a report's turn gives way to a newer one or to the room moving on.
    pub const fn keeps_its_place(self) -> bool {
        matches!(self, Self::Request | Self::Reply | Self::Question | Self::QuestionReply)
    }
}

/// What a member's turn in a room is asked for.
pub struct Asked {
    pub kind: TurnKind,
    /// What the member speaks up about, before the room's lines: a report, a follow-up ([`speak`]).
    pub lead: Option<String>,
    /// The hops of what the turn answers (reports, a request, a reply): a task or message of it carries the chain on.
    pub hops: u8,
    /// What this computer's rules allow the sender of the text it works on: the turn's ceiling.
    pub access: Access,
    /// A report's turn: the report as it came, for a request that still waits when the turn says nothing.
    pub fallback: Option<String>,
    /// A request's turn: the request it takes up.
    pub request: Option<String>,
    /// A reply's turn: the request whose reply it delivers, kept to send again until the turn starts.
    pub delivers: Option<String>,
}

impl Asked {
    const fn of(kind: TurnKind, lead: Option<String>, hops: u8) -> Self {
        Self { kind, lead, hops, access: Access::Allow, fallback: None, request: None, delivers: None }
    }

    const fn room() -> Self {
        Self::of(TurnKind::Room, None, 0)
    }

    const fn mentioned() -> Self {
        Self::of(TurnKind::Mentioned, None, 0)
    }

    const fn follow_up(prompt: String) -> Self {
        Self::of(TurnKind::FollowUp, Some(prompt), 0)
    }
}

/// One member's turn in a room, queued on its group chat's actor ([`chats`]).
pub struct GroupTurn {
    pub lane: Lane,
    pub asked: Asked,
    pub prompt: String,
    /// The newest message `prompt` shows (its `seq`): a reaction goes on what the member saw.
    pub shown: i64,
    /// The room coordinator epoch that asked; a member skips it once Stop/trip/pause bumps it.
    pub epoch: u64,
    /// Per-member generation bumped when `steer()` specifically targets this member.
    pub member_gen: u64,
    /// The group chat's session is new: the prompt shows the room's recent lines, not only those since it spoke.
    pub fresh: bool,
    /// The reply the room sees, or `None` for a pass.
    pub reply: oneshot::Sender<Result<Option<String>>>,
    /// Hash context snapshot acknowledged only after the actor's prompt submission succeeds.
    pub(crate) context: Option<prompt_state::Context>,
    /// The user's message the room turn answers: one a voice call carried makes the reply the call's (`chat::calls`).
    pub answers: Vec<String>,
    /// A bot-initiated turn (`message_group`): the `seq` of the entry that triggered it (`None`: user's last message).
    pub since: Option<i64>,
    /// For a promoted queued or steered user message, the `seq` after which the turn took effect.
    pub after_seq: Option<i64>,
    /// Optional remote workspace scope bound to this room turn.
    pub remote_workspace: Option<crate::store::RemoteGroupWorkspace>,
}

/// One member's result, collected by the scheduler so counters and SQLite writes stay single-threaded.
struct MemberOutcome {
    member: GroupMember,
    replied: Option<String>,
    local_meta: Option<(String, String)>,
    fused: Option<String>,
    notice: Option<String>,
    fatal: Option<anyhow::Error>,
    shown: i64,
}

impl MemberOutcome {
    fn skipped(member: &GroupMember) -> Self {
        Self {
            member: member.clone(),
            replied: None,
            local_meta: None,
            fused: None,
            notice: None,
            fatal: None,
            shown: 0,
        }
    }

    fn notice(member: &GroupMember, text: String) -> Self {
        Self { notice: Some(text), ..Self::skipped(member) }
    }
}

#[derive(Default)]
struct DispatchGate {
    active: AtomicUsize,
    notify: Notify,
    baseline_kanban_rev: OnceLock<Option<u64>>,
}

struct MemberFlight<'a> {
    hub: &'a Hub,
    group: &'a str,
    epoch: u64,
    member: &'a str,
    member_gen: u64,
}

impl Drop for MemberFlight<'_> {
    fn drop(&mut self) {
        self.hub.groups.end_member_gen(self.group, self.epoch, self.member, self.member_gen);
    }
}

struct GatePermit {
    _permit: OwnedSemaphorePermit,
    gate: Arc<DispatchGate>,
}

impl Drop for GatePermit {
    fn drop(&mut self) {
        self.gate.active.fetch_sub(1, Ordering::SeqCst);
        self.gate.notify.notify_waiters();
    }
}

struct DispatchContext {
    hub: Arc<Hub>,
    group: BotConfig,
    members: Vec<GroupMember>,
    lane: Lane,
    epoch: u64,
    member_gen: u64,
    since: Option<i64>,
    entry_id: Option<String>,
    after_seq: Option<i64>,
    round: usize,
    replies: usize,
    since_user: Vec<Entry>,
}

#[cfg(test)]
async fn dispatch_member(
    ctx: Arc<DispatchContext>,
    member: GroupMember,
    semaphore: Arc<Semaphore>,
    gate: Arc<DispatchGate>,
) -> MemberOutcome {
    dispatch_member_inner(&ctx, &member, Some(semaphore), gate, crate::concurrency::Priority::P1Interactive).await
}

async fn dispatch_member_pooled(
    ctx: Arc<DispatchContext>,
    member: GroupMember,
    gate: Arc<DispatchGate>,
    priority: crate::concurrency::Priority,
) -> MemberOutcome {
    dispatch_member_inner(&ctx, &member, None, gate, priority).await
}

struct GroupPermitGuard {
    hub: Arc<Hub>,
    permit: Option<crate::concurrency::GovernorPermit>,
}

impl Drop for GroupPermitGuard {
    fn drop(&mut self) {
        self.permit = None;
        crate::chat::work::wake_waiting_bots(&self.hub);
    }
}

async fn dispatch_member_inner(
    ctx: &DispatchContext,
    member: &GroupMember,
    semaphore: Option<Arc<Semaphore>>,
    gate: Arc<DispatchGate>,
    priority: crate::concurrency::Priority,
) -> MemberOutcome {
    if !member_current(&ctx.hub, &ctx.lane, ctx.epoch, &member.id, ctx.member_gen) {
        return MemberOutcome::skipped(member);
    }
    // One reply thread per (group, member): only this task may ready it for this (epoch, member_gen).
    if !ctx.hub.groups.begin_member_gen(&ctx.lane.chat, ctx.epoch, &member.id, ctx.member_gen) {
        tracing::trace!(group = %ctx.lane.chat, member = %member.id, "group member already in flight");
        return MemberOutcome::skipped(member);
    }
    let _flight = MemberFlight {
        hub: &ctx.hub,
        group: &ctx.lane.chat,
        epoch: ctx.epoch,
        member: &member.id,
        member_gen: ctx.member_gen,
    };
    let permit = match semaphore {
        Some(sem) => acquire_permit(&sem, &gate).await,
        None => None,
    };
    // A local member's group actor acquires the governor permit for its actual turn. Holding a second
    // permit here would deadlock when the global cap is one: this dispatcher would wait for the actor
    // while occupying the only slot. Remote members have no local actor, so their request keeps this permit.
    let _global_permit = if permit.is_none() && matches!(member.kind, MemberKind::Remote { .. }) {
        let global = ctx.hub.concurrency.acquire(priority, crate::concurrency::WorkIsolation::ReadOnlyOrChat).await;
        Some(GroupPermitGuard { hub: Arc::clone(&ctx.hub), permit: Some(global) })
    } else {
        None
    };
    if !member_current(&ctx.hub, &ctx.lane, ctx.epoch, &member.id, ctx.member_gen) {
        return MemberOutcome::skipped(member);
    }
    let mut local_meta = None;
    let (mut answer, shown_to_member) = match &member.kind {
        MemberKind::Local(cfg) => {
            // Its group chat answers, so the member's own chat never holds the room up, nor the room the chat.
            let (chat, fresh) = match chats::ready(&ctx.hub, &ctx.lane.chat, cfg) {
                Ok(ready) => ready,
                Err(error) => {
                    crate::analytics::errors::host_error!(
                        &ctx.hub,
                        "couldn't ready a group chat",
                        group = ctx.lane.chat,
                        member = member.id,
                        error = format!("{error:#}")
                    );
                    return MemberOutcome::notice(member, format!("{} couldn't answer here: {error:#}", member.name));
                }
            };
            let hook_ctx = crate::plugins::HookContext {
                bot_id: Some(member.id.clone()),
                chat_id: Some(ctx.lane.chat.clone()),
                thread_id: Some(chat.clone()),
                group_id: Some(ctx.lane.chat.clone()),
                turn: Some(ctx.hub.store.max_turn(&ctx.lane.chat)),
                source: Some("Group".into()),
                backend: Some(cfg.backend.clone()),
                message_len: None,
                reply_len: None,
                meta: group_turn_hook_meta(
                    &ctx.lane.chat,
                    ctx.round,
                    ctx.replies,
                    fresh,
                    &ctx.members,
                    &ctx.since_user,
                ),
            };
            match ctx.hub.plugins.invoke_hook(Some(&ctx.hub), crate::plugins::EVENT_ON_GROUP_TURN, &hook_ctx).await {
                crate::plugins::HookVerdict::Fuse { reason } => {
                    let safe_reason = sanitize_watchdog_reason(&reason);
                    tracing::info!(
                        group = %ctx.lane.chat,
                        member = %member.id,
                        reason = %safe_reason,
                        "group turn fused by plugin hook"
                    );
                    return MemberOutcome { fused: Some(reason), ..MemberOutcome::skipped(member) };
                }
                other => {
                    crate::plugins::hooks::log_unsupported_verdict(crate::plugins::EVENT_ON_GROUP_TURN, &other);
                }
            }
            if let Some(reason) = builtin_fallback_guard(
                &ctx.hub,
                &ctx.lane,
                &ctx.members,
                &ctx.since_user,
                gate.baseline_kanban_rev.get().copied().flatten(),
            ) {
                return MemberOutcome { fused: Some(reason), ..MemberOutcome::skipped(member) };
            }
            if !member_current(&ctx.hub, &ctx.lane, ctx.epoch, &member.id, ctx.member_gen) {
                return MemberOutcome::skipped(member);
            }
            let (prompt, shown, context) = match ask(
                &ctx.hub,
                &ctx.group,
                &ctx.members,
                member,
                &ctx.lane,
                fresh,
                ctx.entry_id.as_deref(),
                ctx.after_seq,
                None,
            ) {
                Ok(result) => result,
                Err(error) => return MemberOutcome { fatal: Some(error), ..MemberOutcome::skipped(member) },
            };
            let trigger_answers = if let Some(entry_id) = ctx.entry_id.as_deref() {
                vec![entry_id.to_owned()]
            } else {
                match since_last_user_message(&ctx.hub, &ctx.lane) {
                    Ok(since_user) => answers(&since_user),
                    Err(error) => return MemberOutcome { fatal: Some(error), ..MemberOutcome::skipped(member) },
                }
            };
            let (reply, answer) = oneshot::channel();
            local_meta = Some((chat.clone(), cfg.backend.clone()));
            let group_turn = GroupTurn {
                lane: ctx.lane.clone(),
                asked: Asked::room(),
                prompt,
                shown,
                epoch: ctx.epoch,
                member_gen: ctx.member_gen,
                fresh,
                reply,
                context: Some(context),
                answers: trigger_answers,
                since: ctx.since,
                after_seq: ctx.after_seq,
                remote_workspace: ctx.hub.remote_workspace_for(&chat),
            };
            if ctx.hub.send_cmd(&chat, Cmd::Group(group_turn)).is_err() {
                return MemberOutcome { shown, ..MemberOutcome::skipped(member) };
            }
            (answer, shown)
        }
        MemberKind::Remote { target, .. } => {
            if let Some(reason) = builtin_fallback_guard(
                &ctx.hub,
                &ctx.lane,
                &ctx.members,
                &ctx.since_user,
                gate.baseline_kanban_rev.get().copied().flatten(),
            ) {
                return MemberOutcome { fused: Some(reason), ..MemberOutcome::skipped(member) };
            }
            let (prompt, shown, _context) = match ask(
                &ctx.hub,
                &ctx.group,
                &ctx.members,
                member,
                &ctx.lane,
                false,
                ctx.entry_id.as_deref(),
                ctx.after_seq,
                None,
            ) {
                Ok(result) => result,
                Err(error) => return MemberOutcome { fatal: Some(error), ..MemberOutcome::skipped(member) },
            };
            let asked_seq = shown;
            let target = match target.clone() {
                Some(target) => target,
                None => match ctx.hub.network.recipient(&member.id) {
                    Ok(crate::network::Recipient::There(target)) => target,
                    Ok(crate::network::Recipient::Here(_)) => {
                        return MemberOutcome {
                            shown: asked_seq,
                            ..MemberOutcome::notice(
                                member,
                                format!("{} couldn't answer here: resolved as local unexpectedly", member.name),
                            )
                        };
                    }
                    Err(error) => {
                        return MemberOutcome {
                            shown: asked_seq,
                            ..MemberOutcome::notice(member, format!("{} couldn't answer here: {error:#}", member.name))
                        };
                    }
                },
            };
            ctx.hub.groups.set_remote(&ctx.lane.chat, ctx.epoch, &member.id, &format!("Asking {}…", member.name));
            let answer = match super::team::remote::ask_group_member(
                &ctx.hub,
                &ctx.group,
                &member.id,
                &member.name,
                &target,
                &ctx.lane,
                ctx.epoch,
                ctx.member_gen,
                &prompt,
            ) {
                Ok(answer) => answer,
                Err(error) => {
                    ctx.hub.groups.clear_remote(&ctx.lane.chat, ctx.epoch, &member.id);
                    return MemberOutcome {
                        shown: asked_seq,
                        ..MemberOutcome::notice(member, format!("{} couldn't answer here: {error:#}", member.name))
                    };
                }
            };
            (answer, asked_seq)
        }
    };
    let replied = match tokio::time::timeout(ctx.hub.groups.member_timeout(), &mut answer).await {
        Ok(Ok(Ok(Some(text)))) => Some(text),
        Ok(_) => None,
        Err(_) => {
            tokio::spawn(answered_late(
                ctx.hub.clone(),
                ctx.lane.clone(),
                ctx.epoch,
                member.id.clone(),
                ctx.member_gen,
                answer,
            ));
            None
        }
    };
    if matches!(member.kind, MemberKind::Remote { .. }) {
        ctx.hub.groups.clear_remote(&ctx.lane.chat, ctx.epoch, &member.id);
    }
    MemberOutcome {
        member: member.clone(),
        replied,
        local_meta,
        fused: None,
        notice: None,
        fatal: None,
        shown: shown_to_member,
    }
}

async fn acquire_permit(semaphore: &Arc<Semaphore>, gate: &Arc<DispatchGate>) -> Option<GatePermit> {
    gate.active.fetch_add(1, Ordering::SeqCst);
    if let Ok(permit) = semaphore.clone().acquire_owned().await {
        return Some(GatePermit { _permit: permit, gate: gate.clone() });
    }
    gate.active.fetch_sub(1, Ordering::SeqCst);
    None
}

fn current(hub: &Hub, lane: &Lane, epoch: u64) -> bool {
    hub.groups.current(lane, epoch) && !hub.groups.is_tripped(&lane.chat)
}

fn member_current(hub: &Hub, lane: &Lane, epoch: u64, member: &str, member_gen: u64) -> bool {
    hub.groups.is_member_current(lane, epoch, member, member_gen) && !hub.groups.is_tripped(&lane.chat)
}

pub(crate) fn effective_limit(hub: &Hub, group_id: &str) -> usize {
    let meta = stored_meta(hub, group_id);
    let configured = group_meta_max_concurrency(hub, group_id).or(meta.max_concurrency);
    hub.concurrency.effective_group_limit(configured)
}

fn entry_route(entry: &Entry, members: &[GroupMember], admin_id: &str, use_default: bool) -> route::Envelope {
    route::read(&entry.data)
        .unwrap_or_else(|| route::admit(members, entry_kind(entry), &entry.data, admin_id, use_default))
}

fn entry_explicitly_targets_member(entry: &Entry, member: &GroupMember) -> bool {
    let route = entry_route(entry, std::slice::from_ref(member), "", false);
    route.explicit && !route.all && route.targets.contains(&member.id)
}

/// Normalize before persistence; never re-interpret a saved route on replay or roster changes.
pub(crate) fn normalize_route(hub: &Hub, cfg: &BotConfig, kind: EntryKind, data: &mut Value) {
    if !cfg.is_group()
        || !matches!(kind, EntryKind::User | EntryKind::Agent)
        || (kind == EntryKind::Agent && data["final"] == false)
        || route::read(data).is_some()
    {
        return;
    }
    let meta = stored_meta(hub, &cfg.id);
    let route = route::admit(&members(hub, cfg), kind, data, &meta.admin_id, meta.reply_policy != ReplyPolicy::Mention);
    data["route"] = json!(route);
}

fn ask_priority(hub: &Hub, ask: &rooms::PendingAsk, member: &GroupMember) -> crate::concurrency::Priority {
    if ask.forced_steer {
        return crate::concurrency::Priority::P0Foreground;
    }
    if ask.round == 0
        && ask.since.is_none()
        && ask.late.is_none()
        && ask
            .entry_id
            .as_deref()
            .and_then(|id| hub.store.entry(id))
            .is_some_and(|entry| entry_explicitly_targets_member(&entry, member))
    {
        return crate::concurrency::Priority::P0Foreground;
    }
    crate::concurrency::Priority::P1Interactive
}

fn group_meta_max_concurrency(hub: &Hub, group_id: &str) -> Option<u8> {
    let raw = hub.store.kv_get(&format!("group_meta:{group_id}"))?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value
        .get("maxConcurrency")
        .and_then(Value::as_u64)
        .and_then(|n| u8::try_from(n).ok())
        .filter(|&n| n >= 1 && n <= u8::try_from(crate::concurrency::MAX_CONCURRENCY).unwrap_or(u8::MAX))
}

/// Existing local agent bots or valid remote network addresses (not groups, not the group itself).
pub fn valid_members(store: &Store, group_id: &str, ids: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for id in ids.iter().map(|i| i.trim()) {
        let remote = crate::network::is_remote_address(id);
        let duplicate = out.iter().any(|o| if remote { o.eq_ignore_ascii_case(id) } else { o == id });
        if id.is_empty() || id == group_id || duplicate {
            continue;
        }
        // `@` members must be fully qualified remote addresses (`is_remote_address`); bare
        // `agent@cloud` parses as an Address but is rejected (needs `agent@cloud.<network>`).
        if id.contains('@') {
            if remote {
                out.push(id.to_owned());
            }
            continue;
        }
        match store.bot(id)? {
            Some(row) if !row.deleted && row.config.kind == BotKind::Agent => out.push(id.to_owned()),
            Some(row) if row.config.is_group() => bail!("a group can't be a member of another group"),
            None if remote => out.push(id.to_owned()),
            _ => {}
        }
    }
    if out.is_empty() {
        bail!("a group needs at least one bot");
    }
    Ok(out)
}

/// A group the user made whose members and bound project workspace match `members` and `projects`.
pub fn with_members(store: &Store, members: &[String], projects: &[String]) -> Result<Option<String>> {
    let normalize = |ids: &[String]| -> Vec<String> {
        let mut v: Vec<String> = ids
            .iter()
            .map(|id| if crate::network::is_remote_address(id) { id.to_lowercase() } else { id.clone() })
            .collect();
        v.sort();
        v
    };
    let wanted = normalize(members);
    Ok(store.bots()?.into_iter().find_map(|row| {
        (!row.deleted
            && row.config.is_group()
            && row.config.conversation.is_none()
            && normalize(&row.config.members) == wanted
            && row.config.projects == projects)
            .then_some(row.config.id)
    }))
}

/// Pushes current remote workspace policy (or revocation) to remote (`agent@computer`) group members.
pub fn sync_remote_workspaces(hub: &Hub, group: &BotConfig, removed: &[String], delete_all: bool) {
    if !group.is_group() {
        return;
    }
    if delete_all {
        for member in removed.iter().filter(|m| m.contains('@')) {
            super::team::remote::send_group_workspace_sync(hub, group, member, true);
        }
        return;
    }
    for member in removed.iter().filter(|m| m.contains('@')) {
        super::team::remote::send_group_workspace_sync(hub, group, member, true);
    }
    for member in group.members.iter().filter(|m| m.contains('@')) {
        super::team::remote::send_group_workspace_sync(hub, group, member, false);
    }
}

fn synthetic_user_entry(group_id: &str, data: &Value) -> Entry {
    Entry {
        id: String::new(),
        seq: 0,
        bot_id: group_id.to_owned(),
        rev: 0,
        kind: EntryKind::User.as_str().to_owned(),
        turn: 0,
        data: data.clone(),
        created_at: 0,
        updated_at: 0,
    }
}

fn targets_for_entry(hub: &Hub, cfg: &BotConfig, entry: &Entry) -> Vec<String> {
    let meta = stored_meta(hub, &cfg.id);
    let group_members = members(hub, cfg);
    responders(&group_members, std::slice::from_ref(entry), meta.reply_policy, &meta.admin_id)
        .into_iter()
        .map(|m| m.id.clone())
        .collect()
}

/// Returns textual @-handles that are not present members. The same `names` matcher used for dispatch is
/// authoritative, including CJK adjacency, display-name aliases, remote qualification, and file boundaries.
#[cfg(test)]
fn unmatched_text_mentions(members: &[GroupMember], text: &str) -> Vec<String> {
    route::missing(members, text)
}

/// Adds one visible notice for an active textual mention that cannot route to a present member.
fn notify_unmatched_text_mentions(
    hub: &Hub,
    group_id: &str,
    lane: &Lane,
    _members: &[GroupMember],
    entry: &Entry,
) -> bool {
    if !matches!(entry.kind.as_str(), "user" | "agent") || work_line(entry) {
        return false;
    }
    let missing = route::read(&entry.data).map_or_else(Vec::new, |route| route.missing);
    if missing.is_empty() {
        return false;
    }
    let handles = missing
        .iter()
        .filter(|handle| !handle.is_empty())
        .map(|handle| format!("@{handle}"))
        .collect::<Vec<_>>()
        .join(", ");
    let text = if handles.is_empty() {
        format!("有 {} 个提及无法匹配群成员；请检查成员名称或使用群内 @ 提及。", missing.len())
    } else {
        format!("提及无法匹配群成员 {handles}；请检查成员名称或使用群内 @ 提及。")
    };
    let data = json!({
        "text": text,
        "style": NoticeStyle::Error,
        "sourceEntryId": entry.id,
    });
    let id = format!("group-missing-mention:{}", entry.id);
    match hub.add_entry_once(&id, lane, EntryKind::Notice, hub.store.max_turn(group_id), &data) {
        Ok((_, added)) => added,
        Err(error) => {
            tracing::warn!(
                group = group_id,
                entry = entry.id,
                error = format!("{error:#}"),
                "couldn't save a missing group mention notice"
            );
            false
        }
    }
}

/// Rule d: returns `true` when an incoming user message in `cfg` must enter `queued` (all concurrency slots
/// occupied or all target bots currently busy).
pub fn should_queue_message(hub: &Hub, cfg: &BotConfig, data: &Value) -> bool {
    if !hub.groups.is_running(&cfg.id) {
        return false;
    }
    let synthetic = synthetic_user_entry(&cfg.id, data);
    let targets = targets_for_entry(hub, cfg, &synthetic);
    let limit = effective_limit(hub, &cfg.id);
    hub.groups.should_queue(&cfg.id, &targets, limit)
}

/// Rule b: resolves who `steer()` cancels and dispatches to:
/// 1. Configured `group_meta.admin_id` (if valid member)
/// 2. Group's `lead` bot
/// 3. Specific `@`-mentioned member(s) in this steered message (ignoring `@all` / `@everyone`)
/// 4. First member in the group
fn resolve_steer_targets(members: &[GroupMember], admin_id: &str, entry: &Entry) -> Vec<String> {
    if !admin_id.is_empty() && members.iter().any(|m| m.id == admin_id) {
        return vec![admin_id.to_owned()];
    }
    if let Some(lead) = members.iter().find(|m| m.lead) {
        return vec![lead.id.clone()];
    }
    let route = entry_route(entry, members, "", false);
    if route.explicit && !route.all {
        return route.targets.into_iter().filter(|id| members.iter().any(|member| member.id == *id)).collect();
    }
    members.first().map(|m| vec![m.id.clone()]).unwrap_or_default()
}

/// Claims durably before synchronous room admission, then records completion. An interrupted claim is retryable:
/// room state is process-local, and the in-process ledger also prevents re-admission if the completion write fails.
fn admit_dispatch<T>(hub: &Hub, id: &str, admit: impl FnOnce() -> T) -> Option<T> {
    use crate::LockExt as _;
    let mut admitted = hub.groups.dispatch.locked();
    let entry = hub.store.entry(id)?;
    if entry.data["routeDispatched"] == true {
        admitted.remove(id);
        return None;
    }
    if admitted.contains(id) {
        if complete_dispatch(hub, id) {
            admitted.remove(id);
        }
        return None;
    }
    if let Err(error) = hub.edit_entry(id, |entry| {
        entry.data["routeDispatch"] = json!("claimed");
        Ok(true)
    }) {
        tracing::warn!(entry = id, error = format!("{error:#}"), "couldn't claim group route dispatch");
        return None;
    }
    let result = admit();
    if !complete_dispatch(hub, id) {
        admitted.insert(id.to_owned());
    }
    Some(result)
}

fn complete_dispatch(hub: &Hub, id: &str) -> bool {
    match hub.edit_entry(id, |entry| {
        entry.data["routeDispatch"] = json!("complete");
        entry.data["routeDispatched"] = true.into();
        Ok(true)
    }) {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!(entry = id, error = format!("{error:#}"), "couldn't complete group route dispatch");
            false
        }
    }
}

/// Dispatches an already-`sent` user entry (`entry_id`) into the room's slot pool without cancelling peers.
pub fn dispatch_sent(hub: &Arc<Hub>, group: &BotConfig, lane: Lane, entry_id: &str) {
    dream_recount_local_members(hub, &group.members);
    let Some(entry) = hub.store.entry(entry_id) else {
        start(hub, group, lane);
        return;
    };
    let conversation = group.conversation.is_some();
    if conversation {
        analytics::capture(hub, Event::ConversationMessaged, serde_json::Map::new());
    }
    let meta = stored_meta(hub, &group.id);
    let targets = targets_for_entry(hub, group, &entry);
    let group_members = members(hub, group);
    let Some((spawn_epoch, dropped, _budget_id)) = admit_dispatch(hub, entry_id, || {
        let unmatched_mention = entry.kind == EntryKind::User.as_str()
            && notify_unmatched_text_mentions(hub, &group.id, &lane, &group_members, &entry);
        if targets.is_empty() && meta.reply_policy == ReplyPolicy::Mention && !unmatched_mention {
            let data = json!({
                "text": "没有人被 @ 提及，本群设为「仅限提及」时只回应 @ 提及。",
                "style": NoticeStyle::Info,
            });
            hub.add_entry(&lane, EntryKind::Notice, hub.store.max_turn(&group.id), &data);
        }
        hub.groups.dispatch_asks(&lane, &targets, Some(entry_id), None, entry.seq, true, conversation)
    }) else {
        return;
    };
    speak::dropped(hub, &group.id, dropped);
    if let Some(epoch) = spawn_epoch {
        spawn_coordinator(hub, group.id.clone(), lane, epoch);
    }
}

/// The user wrote (or answered a durable approval) in a group lane: dispatch the latest user turn into the slot pool.
pub fn start(hub: &Arc<Hub>, group: &BotConfig, lane: Lane) {
    if let Ok(since_user) = since_last_user_message(hub, &lane)
        && let Some(entry) = since_user.first().filter(|e| e.kind == EntryKind::User.as_str())
    {
        dispatch_sent(hub, group, lane, &entry.id);
        return;
    }
    dream_recount_local_members(hub, &group.members);
    let meta = stored_meta(hub, &group.id);
    let since_user = since_last_user_message(hub, &lane).unwrap_or_default();
    let group_members = members(hub, group);
    let targets: Vec<String> = responders(&group_members, &since_user, meta.reply_policy, &meta.admin_id)
        .into_iter()
        .map(|m| m.id.clone())
        .collect();
    let trigger_seq = since_user.first().map_or(0, |e| e.seq);
    let conversation = group.conversation.is_some();
    if conversation {
        analytics::capture(hub, Event::ConversationMessaged, serde_json::Map::new());
    }
    let (spawn_epoch, dropped, _) =
        hub.groups.dispatch_asks(&lane, &targets, None, None, trigger_seq, true, conversation);
    speak::dropped(hub, &group.id, dropped);
    if let Some(epoch) = spawn_epoch {
        spawn_coordinator(hub, group.id.clone(), lane, epoch);
    }
}

/// A bot posted into a group lane via `message_group` at `seq`: dispatch its responders into the slot pool.
pub fn start_from(hub: &Arc<Hub>, group: &BotConfig, lane: Lane, seq: i64) {
    if stored_meta(hub, &group.id).chat_paused {
        notify_group_runtime(hub, group);
        return;
    }
    let Some(entry) = hub
        .store
        .messages_after(&lane, seq - 1, HISTORY_LINES)
        .unwrap_or_default()
        .into_iter()
        .find(|entry| entry.seq == seq && is_active_group_entry(entry))
    else {
        return;
    };
    let meta = stored_meta(hub, &group.id);
    let group_members = members(hub, group);
    let targets: Vec<String> =
        responders(&group_members, std::slice::from_ref(&entry), meta.reply_policy, &meta.admin_id)
            .into_iter()
            .map(|m| m.id.clone())
            .collect();
    let Some((spawn_epoch, dropped, _)) = admit_dispatch(hub, &entry.id, || {
        notify_unmatched_text_mentions(hub, &group.id, &lane, &group_members, &entry);
        hub.groups.dispatch_asks(
            &lane,
            &targets,
            None,
            Some(seq),
            seq.saturating_sub(1),
            false,
            group.conversation.is_some(),
        )
    }) else {
        return;
    };
    speak::dropped(hub, &group.id, dropped);
    if let Some(epoch) = spawn_epoch {
        spawn_coordinator(hub, group.id.clone(), lane, epoch);
    }
}

fn cancel_local_members(hub: &Hub, group_id: &str, members: &[String]) {
    for member in members {
        if !crate::network::is_remote_address(member) {
            let _ = hub.send_cmd(&chats::id(group_id, member), Cmd::CancelGroup { chat: group_id.to_owned() });
        }
    }
}

fn dream_recount_local_members(hub: &Hub, members: &[String]) {
    for member in members {
        if !crate::network::is_remote_address(member) {
            let _ = hub.send_cmd(member, Cmd::DreamRecount);
        }
    }
}

/// Queues a user message while a room turn is running, or promotes and starts it if the room just finished.
pub fn enqueue_or_start(hub: &Arc<Hub>, group: &BotConfig, lane: Lane, entry_id: &str) {
    if let Some(dropped) = hub.groups.enqueue_if_running(&lane, entry_id, group.conversation.is_some()) {
        speak::dropped(hub, &group.id, dropped);
        return;
    }
    if let Some(mut e) = hub.store.entry(entry_id)
        && e.data["status"] == "queued"
    {
        e.data["status"] = "sent".into();
        hub.set_entry(entry_id, &e.data);
        hub.emit_bot(&group.id);
    }
    dispatch_sent(hub, group, lane, entry_id);
}

/// Rule b: promotes a queued user message and interrupts ONLY the group admin (or fallback: lead -> mentioned -> first
/// member), leaving non-admin replies in flight undisturbed.
pub fn steer(hub: &Arc<Hub>, group: &BotConfig, entry_id: &str) -> Result<()> {
    let lane = Lane::main(&group.id);
    let entry = hub.store.entry(entry_id).ok_or_else(|| anyhow!("that message isn't waiting any more"))?;
    let meta = stored_meta(hub, &group.id);
    let group_members = members(hub, group);
    let targets = resolve_steer_targets(&group_members, &meta.admin_id, &entry);
    let after_seq = hub.store.messages_after(&lane, 0, 1).ok().and_then(|v| v.last().map(|e| e.seq));
    let trigger_seq = after_seq.unwrap_or(entry.seq);
    let Some((spawn_epoch, dropped, _)) = hub.groups.steer_entry_targeted(
        &lane,
        entry_id,
        &targets,
        after_seq,
        trigger_seq,
        group.conversation.is_some(),
    ) else {
        anyhow::bail!("that message isn't waiting any more");
    };
    speak::dropped(hub, &group.id, dropped);
    if let Some(mut e) = hub.store.entry(entry_id) {
        e.data["status"] = "sent".into();
        hub.set_entry(entry_id, &e.data);
    }
    super::team::remote::cancel_group_member_waiters(hub, &group.id, &targets);
    cancel_local_members(hub, &group.id, &targets);
    notify_group_runtime(hub, group);
    dream_recount_local_members(hub, &group.members);
    if let Some(epoch) = spawn_epoch {
        spawn_coordinator(hub, group.id.clone(), lane, epoch);
    }
    Ok(())
}

/// Cancels a queued user message before it runs and deletes its uploaded attachments.
pub fn unqueue(hub: &Hub, group: &BotConfig, entry_id: &str) -> Result<()> {
    if !hub.groups.unqueue_entry(&group.id, entry_id) {
        anyhow::bail!("that message isn't waiting any more");
    }
    if let Some(mut e) = hub.store.entry(entry_id) {
        e.data["status"] = "cancelled".into();
        e.data["removed"] = true.into();
        hub.set_entry(entry_id, &e.data);
        let ids: Vec<String> = e.data["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["id"].as_str().map(str::to_owned))
            .collect();
        if !ids.is_empty() {
            let root = crate::chat::uploads::root(group);
            for id in ids {
                if let Err(error) = crate::chat::uploads::remove(&root, &id) {
                    tracing::warn!(
                        group = %group.id,
                        error = format!("{error:#}"),
                        "couldn't delete a removed group message's file"
                    );
                }
            }
        }
        hub.emit_bot(&group.id);
    }
    Ok(())
}

/// Stop in `group`: ends its room turn, cancels queued user messages, and drops the members' words that hadn't
/// started ([`Rooms::stop`]). In a conversation it cancels the requests there too.
pub fn stop(hub: &Hub, group: &str) {
    crate::chat::team::conversation::cancel(hub, group);
    let Some((drained, dropped)) = hub.groups.stop_and_drain(group) else { return };
    speak::dropped(hub, group, dropped);
    for entry_id in drained {
        if let Some(mut e) = hub.store.entry(&entry_id) {
            e.data["status"] = "cancelled".into();
            hub.set_entry(&entry_id, &e.data);
        }
    }
    super::team::remote::cancel_group_waiters(hub, group);
    let Ok(Some(row)) = hub.store.bot(group) else { return };
    cancel_local_members(hub, group, &row.config.members);
    notify_group_runtime(hub, &row.config);
}

/// Pauses automatic group chatter (`chatPaused: true`) without killing member standalone `work` threads.
pub fn pause_chatter(hub: &Hub, group_id: &str) {
    let _ = hub.groups.pause_chatter(group_id);
    super::team::remote::cancel_group_waiters(hub, group_id);
    if let Ok(Some(row)) = hub.store.bot(group_id) {
        cancel_local_members(hub, group_id, &row.config.members);
        notify_group_runtime(hub, &row.config);
    }
}

/// Clears any stale trip flag when the user explicitly resumes group chat (`chatPaused: false`).
pub fn resume_chatter(hub: &Hub, group_id: &str) {
    hub.groups.clear_trip(group_id);
    if let Ok(Some(row)) = hub.store.bot(group_id) {
        notify_group_runtime(hub, &row.config);
    }
}

fn notify_group_runtime(hub: &Hub, group: &BotConfig) {
    hub.emit_bot(&group.id);
    push::live_activity_update(hub, &group.id, &hub.group_runtime(group));
}

fn promote_queued_entry(hub: &Hub, group_id: &str, entry_id: &str) {
    if let Some(mut e) = hub.store.entry(entry_id)
        && e.data["status"] == "queued"
    {
        e.data["status"] = "sent".into();
        hub.set_entry(entry_id, &e.data);
        hub.emit_bot(group_id);
        if let Ok(cfg) = group(hub, group_id) {
            dream_recount_local_members(hub, &cfg.members);
        }
    }
}

struct BudgetState {
    replies: usize,
    baseline_kanban_rev: Option<u64>,
    entry_id: Option<String>,
    after_seq: Option<i64>,
    since: Option<i64>,
    late: Option<i64>,
    trigger_seq: i64,
    limit_emitted: bool,
}

impl BudgetState {
    fn from_ask(hub: &Hub, group_id: &str, ask: &rooms::PendingAsk) -> Self {
        Self {
            replies: 0,
            baseline_kanban_rev: kanban_revision(hub, group_id),
            entry_id: ask.entry_id.clone(),
            after_seq: ask.after_seq,
            since: ask.since,
            late: ask.late,
            trigger_seq: ask.trigger_seq,
            limit_emitted: false,
        }
    }

    fn since_entries(&self, hub: &Hub, lane: &Lane) -> Result<Vec<Entry>> {
        if let Some(seq) = self.since.or(self.late) {
            return Ok(hub
                .store
                .messages_after(lane, seq - 1, HISTORY_LINES)?
                .into_iter()
                .filter(is_active_group_entry)
                .collect());
        }
        if let Some(entry_id) = self.entry_id.as_deref()
            && let Some(trigger) = hub.store.entry(entry_id)
        {
            let floor = self.after_seq.unwrap_or(trigger.seq);
            let mut out = vec![trigger];
            for e in hub.store.messages_after(lane, floor, HISTORY_LINES)? {
                if e.id != entry_id && e.kind == EntryKind::Agent.as_str() {
                    out.push(e);
                }
            }
            return Ok(out);
        }
        since_last_user_message(hub, lane)
    }
}

fn since_for_ask(hub: &Hub, lane: &Lane, ask: &rooms::PendingAsk) -> Result<Vec<Entry>> {
    if let Some(seq) = ask.since.or(ask.late) {
        return Ok(hub
            .store
            .messages_after(lane, seq - 1, HISTORY_LINES)?
            .into_iter()
            .filter(is_active_group_entry)
            .collect());
    }
    if let Some(entry_id) = ask.entry_id.as_deref()
        && let Some(trigger) = hub.store.entry(entry_id)
    {
        let floor = ask.after_seq.unwrap_or(trigger.seq);
        let mut out = vec![trigger];
        for e in hub.store.messages_after(lane, floor, HISTORY_LINES)? {
            if e.id != entry_id && e.kind == EntryKind::Agent.as_str() {
                out.push(e);
            }
        }
        return Ok(out);
    }
    since_last_user_message(hub, lane)
}

/// Runs the group's slot-pool coordinator in the background: dispatches ready targets immediately up to the
/// concurrency limit, backfills queued user entries as soon as any member frees a slot, and exits atomically
/// when idle.
pub(super) fn spawn_coordinator(hub: &Arc<Hub>, group_id: String, lane: Lane, epoch: u64) {
    let hub = hub.clone();
    tokio::spawn(async move {
        if let Ok(cfg) = group(&hub, &group_id) {
            notify_group_runtime(&hub, &cfg);
        }
        if let Err(error) = run_coordinator(&hub, &group_id, &lane, epoch).await {
            tracing::warn!(group = group_id, error = format!("{error:#}"), "room coordinator failed");
        }
        if let Ok(cfg) = group(&hub, &group_id) {
            notify_group_runtime(&hub, &cfg);
        }
    });
}

fn promote_next_queued_into_asks(
    hub: &Hub,
    lane: &Lane,
    epoch: u64,
    members: &[GroupMember],
    meta: &crate::api::group_meta::GroupMeta,
    active: &HashSet<String>,
    budgets: &mut HashMap<u64, BudgetState>,
) -> bool {
    let group_id = &lane.chat;
    let pending_members = hub.groups.pending_members(group_id, epoch);
    for candidate_id in hub.groups.queued_candidates(group_id, lane, epoch) {
        let Some(entry) = hub.store.entry(&candidate_id) else {
            let _ = hub.groups.claim_queued_entry(group_id, epoch, &candidate_id);
            continue;
        };
        let targets: Vec<String> = responders(members, std::slice::from_ref(&entry), meta.reply_policy, &meta.admin_id)
            .into_iter()
            .map(|m| m.id.clone())
            .collect();
        let can_start =
            targets.is_empty() || targets.iter().any(|t| !active.contains(t) && !pending_members.contains(t));
        if !can_start {
            continue;
        }
        let Some(budget_id) = hub.groups.claim_queued_entry(group_id, epoch, &candidate_id) else {
            continue;
        };
        let after_seq = hub.store.messages_after(lane, 0, 1).ok().and_then(|v| v.last().map(|e| e.seq));
        promote_queued_entry(hub, group_id, &candidate_id);
        if targets.is_empty() {
            if meta.reply_policy == ReplyPolicy::Mention {
                let data = json!({
                    "text": "没有人被 @ 提及，本群设为「仅限提及」时只回应 @ 提及。",
                    "style": NoticeStyle::Info,
                });
                hub.add_entry(lane, EntryKind::Notice, hub.store.max_turn(group_id), &data);
            }
            return true;
        }
        let trigger_seq = after_seq.unwrap_or(entry.seq);
        budgets.insert(
            budget_id,
            BudgetState {
                replies: 0,
                baseline_kanban_rev: kanban_revision(hub, group_id),
                entry_id: Some(candidate_id.clone()),
                after_seq,
                since: None,
                late: None,
                trigger_seq,
                limit_emitted: false,
            },
        );
        let asks = targets
            .into_iter()
            .map(|member_id| rooms::PendingAsk {
                member_id,
                member_gen: 0,
                round: 0,
                budget_id,
                entry_id: Some(candidate_id.clone()),
                after_seq,
                since: None,
                late: None,
                cited_seq: None,
                forced_steer: false,
                trigger_seq,
            })
            .collect();
        hub.groups.push_asks(group_id, epoch, asks);
        return true;
    }
    false
}

async fn run_coordinator(hub: &Arc<Hub>, group_id: &str, lane: &Lane, epoch: u64) -> Result<()> {
    let wake = hub.groups.room_wake(group_id);
    let mut asked: HashMap<String, i64> = HashMap::new();
    let mut in_flight_shown: HashMap<String, i64> = HashMap::new();
    let mut budgets: HashMap<u64, BudgetState> = HashMap::new();
    let mut active: HashMap<String, (u64, u64, usize, tokio::task::AbortHandle)> = HashMap::new();
    let mut joins: JoinSet<(String, u64, MemberOutcome)> = JoinSet::new();
    let mut last_reply: Option<Reply> = None;

    loop {
        if !current(hub, lane, epoch) {
            abort_joins(&mut joins, hub, group_id, epoch).await;
            return Ok(());
        }

        // Apply any targeted steer cancellations immediately without interrupting non-target members.
        for cancelled in hub.groups.take_steered_cancels(group_id, epoch) {
            if let Some((_, _, _, handle)) = active.remove(&cancelled) {
                handle.abort();
            }
            in_flight_shown.remove(&cancelled);
        }

        let cfg = group(hub, group_id)?;
        let group_members = members(hub, &cfg);
        let meta = stored_meta(hub, group_id);
        let (max_rounds, max_replies) =
            (cfg.limits.count(LimitKey::GroupRounds), cfg.limits.count(LimitKey::GroupReplies));
        let effective = effective_limit(hub, group_id);

        // 1. Dispatch forced steers immediately so non-admins in normal slots never block an admin steer.
        let active_keys: HashSet<String> = active.keys().cloned().collect();
        for ask in hub.groups.pop_forced_steers(group_id, epoch, &active_keys) {
            let Some(member) = group_members.iter().find(|m| m.id == ask.member_id).cloned() else {
                continue;
            };
            let budget = budgets.entry(ask.budget_id).or_insert_with(|| BudgetState::from_ask(hub, group_id, &ask));
            let since_user = since_for_ask(hub, lane, &ask)?;
            let gate = Arc::new(DispatchGate::default());
            let _ = gate.baseline_kanban_rev.set(budget.baseline_kanban_rev);
            let ctx = Arc::new(DispatchContext {
                hub: hub.clone(),
                group: cfg.clone(),
                members: group_members.clone(),
                lane: lane.clone(),
                epoch,
                member_gen: ask.member_gen,
                since: ask.since,
                entry_id: ask.entry_id.clone(),
                after_seq: ask.after_seq,
                round: ask.round,
                replies: budget.replies,
                since_user,
            });
            let dispatched_seq =
                hub.store.messages_after(lane, 0, 1).ok().and_then(|v| v.last().map(|e| e.seq)).unwrap_or(0);
            in_flight_shown.insert(member.id.clone(), dispatched_seq);
            let mid = member.id.clone();
            let mgen = ask.member_gen;
            let bid = ask.budget_id;
            let round = ask.round;
            let handle = joins.spawn(async move {
                let outcome =
                    dispatch_member_pooled(ctx, member, gate, crate::concurrency::Priority::P0Foreground).await;
                (mid, mgen, outcome)
            });
            active.insert(ask.member_id, (mgen, bid, round, handle));
        }

        // 2. Fill free slots up to `effective`: round-0 asks -> queued backfill (Rule c) -> round > 0 cited asks.
        while active.len() < effective {
            if !current(hub, lane, epoch) {
                abort_joins(&mut joins, hub, group_id, epoch).await;
                return Ok(());
            }
            let active_keys: HashSet<String> = active.keys().cloned().collect();
            let next_ask = if let Some(ask) = hub.groups.pop_ready_ask(group_id, epoch, &active_keys, true) {
                Some(ask)
            } else if promote_next_queued_into_asks(hub, lane, epoch, &group_members, &meta, &active_keys, &mut budgets)
            {
                continue;
            } else {
                hub.groups.pop_ready_ask(group_id, epoch, &active_keys, false)
            };

            let Some(ask) = next_ask else {
                break;
            };
            let Some(member) = group_members.iter().find(|m| m.id == ask.member_id).cloned() else {
                continue;
            };
            if ask.round > 0 && stored_meta(hub, group_id).chat_paused {
                let targets = hub.groups.drop_later_round_asks(group_id, epoch);
                defer_explicit_mentions(hub, group_id, lane, &targets, "chatPaused");
                continue;
            }
            if ask.round > 0
                && ask.cited_seq.is_some_and(|s| {
                    hub.store.last_spoke(lane, &ask.member_id) >= s
                        || asked.get(&ask.member_id).copied().unwrap_or(0) >= s
                })
            {
                continue;
            }
            let budget = budgets.entry(ask.budget_id).or_insert_with(|| BudgetState::from_ask(hub, group_id, &ask));
            let deferred_targets = vec![ask.member_id.clone()];
            if budget.replies >= MAX_SAFETY_CEILING {
                let targets = if ask.round > 0 { deferred_targets } else { Vec::new() };
                if budget.limit_emitted {
                    defer_targets(hub, group_id, lane, &targets, "safety ceiling reached");
                } else {
                    budget.limit_emitted = true;
                    safety_capped(hub, group_id, lane, "replies", budget.replies, &targets);
                }
                continue;
            }
            if max_replies.is_some_and(|max| budget.replies >= max) {
                let targets = if ask.round > 0 { deferred_targets } else { Vec::new() };
                if budget.limit_emitted {
                    defer_targets(hub, group_id, lane, &targets, "groupReplies limit reached");
                } else {
                    budget.limit_emitted = true;
                    limited(hub, group_id, lane, LimitKey::GroupReplies, budget.replies, &targets);
                }
                continue;
            }
            if max_rounds.is_some_and(|max| ask.round >= max) {
                let targets = if ask.round > 0 { deferred_targets } else { Vec::new() };
                if budget.limit_emitted {
                    defer_explicit_mentions(hub, group_id, lane, &targets, "groupRounds limit reached");
                } else {
                    budget.limit_emitted = true;
                    limited(hub, group_id, lane, LimitKey::GroupRounds, ask.round, &targets);
                }
                continue;
            }
            let since_user = since_for_ask(hub, lane, &ask)?;
            let gate = Arc::new(DispatchGate::default());
            let _ = gate.baseline_kanban_rev.set(budget.baseline_kanban_rev);
            let ctx = Arc::new(DispatchContext {
                hub: hub.clone(),
                group: cfg.clone(),
                members: group_members.clone(),
                lane: lane.clone(),
                epoch,
                member_gen: ask.member_gen,
                since: ask.since,
                entry_id: ask.entry_id.clone(),
                after_seq: ask.after_seq,
                round: ask.round,
                replies: budget.replies,
                since_user,
            });
            let dispatched_seq =
                hub.store.messages_after(lane, 0, 1).ok().and_then(|v| v.last().map(|e| e.seq)).unwrap_or(0);
            in_flight_shown.insert(member.id.clone(), dispatched_seq);
            let mid = member.id.clone();
            let mgen = ask.member_gen;
            let bid = ask.budget_id;
            let round = ask.round;
            let priority = ask_priority(hub, &ask, &member);
            let handle = joins.spawn(async move {
                let outcome = dispatch_member_pooled(ctx, member, gate, priority).await;
                (mid, mgen, outcome)
            });
            active.insert(ask.member_id, (mgen, bid, round, handle));
        }

        // 3. When all active tasks and queued/pending asks drain, run any pending late follow-up or speak turn.
        if active.is_empty() {
            let allow_late = !stored_meta(hub, group_id).chat_paused;
            if let Some((late_seq, budget_id)) = hub.groups.take_late_if_allowed(group_id, epoch, allow_late) {
                let since_late = hub.store.messages_after(lane, late_seq - 1, HISTORY_LINES)?;
                let targets: Vec<String> =
                    cited(&group_members, &since_late, &asked).into_iter().map(|m| m.id.clone()).collect();
                if !targets.is_empty() {
                    budgets.insert(
                        budget_id,
                        BudgetState {
                            replies: 0,
                            baseline_kanban_rev: kanban_revision(hub, group_id),
                            entry_id: None,
                            after_seq: None,
                            since: None,
                            late: Some(late_seq),
                            trigger_seq: late_seq - 1,
                            limit_emitted: false,
                        },
                    );
                    let asks = targets
                        .into_iter()
                        .map(|member_id| rooms::PendingAsk {
                            member_id,
                            member_gen: 0,
                            round: 0,
                            budget_id,
                            entry_id: None,
                            after_seq: None,
                            since: None,
                            late: Some(late_seq),
                            cited_seq: None,
                            forced_steer: false,
                            trigger_seq: late_seq - 1,
                        })
                        .collect();
                    hub.groups.push_asks(group_id, epoch, asks);
                    continue;
                }
            }
            if let Some(words) = hub.groups.take_speak_for_coordinator(group_id, epoch) {
                if let Err(error) = speak::run(hub, group_id, lane, epoch, words, &mut asked).await {
                    tracing::warn!(group = group_id, error = format!("{error:#}"), "room speak turn failed");
                }
                continue;
            }
            let dropped_cited = hub.groups.drop_later_round_asks(group_id, epoch);
            if !dropped_cited.is_empty() {
                let targets = dropped_cited;
                if !targets.is_empty() {
                    let reason = if allow_late { "watchdog" } else { "chatPaused" };
                    defer_explicit_mentions(hub, group_id, lane, &targets, reason);
                }
            }
            if hub.groups.finish_if_idle(group_id, epoch, allow_late) {
                break;
            }
            continue;
        }

        tokio::select! {
            Some(joined) = joins.join_next(), if !joins.is_empty() => {
                let (member_id, member_gen, outcome) = match joined {
                    Ok(res) => res,
                    Err(error) => {
                        if !error.is_cancelled() {
                            tracing::warn!(group = group_id, error = format!("{error:#}"), "group member task failed");
                        }
                        continue;
                    }
                };
                if active.get(&member_id).is_none_or(|(cur_gen, _, _, _)| *cur_gen != member_gen) {
                    continue;
                }
                let (_, budget_id, round, _) = active.remove(&member_id).expect("checked active");
                in_flight_shown.remove(&member_id);
                crate::chat::work::wake_waiting_bots(hub);

                if let Some(error) = outcome.fatal {
                    abort_joins(&mut joins, hub, group_id, epoch).await;
                    return Err(error);
                }
                if let Some(text) = outcome.notice {
                    post_member_notice(hub, group_id, lane, &text);
                }
                if let Some(reason) = outcome.fused {
                    trip_room(hub, group_id, lane, Some(epoch), &reason);
                    abort_joins(&mut joins, hub, group_id, epoch).await;
                    return Ok(());
                }
                if outcome.shown > 0 {
                    asked.insert(outcome.member.id.clone(), outcome.shown);
                }
                if let Some(text) = outcome.replied {
                    let Some(budget) = budgets.get_mut(&budget_id) else { continue };
                    budget.replies += 1;
                    if let Some((thread_id, backend)) = outcome.local_meta {
                        let after_hub = Arc::clone(hub);
                        let after_ctx = crate::plugins::HookContext {
                            bot_id: Some(outcome.member.id.clone()),
                            chat_id: Some(lane.chat.clone()),
                            thread_id: Some(thread_id),
                            group_id: Some(group_id.to_owned()),
                            turn: Some(hub.store.max_turn(group_id)),
                            source: Some("Group".into()),
                            backend: Some(backend),
                            message_len: None,
                            reply_len: Some(text.len()),
                            meta: json!({
                                "round": round,
                                "replies": budget.replies,
                                "groupId": group_id,
                            }),
                        };
                        tokio::spawn(async move {
                            let verdict = after_hub
                                .plugins
                                .invoke_hook(Some(&after_hub), crate::plugins::EVENT_AFTER_REPLY, &after_ctx)
                                .await;
                            crate::plugins::hooks::log_unsupported_verdict(crate::plugins::EVENT_AFTER_REPLY, &verdict);
                        });
                    }
                    last_reply = Some(Reply::of(&outcome.member, text));

                    let hit_max_replies = max_replies.is_some_and(|max| budget.replies >= max);
                    if budget.replies >= MAX_SAFETY_CEILING || hit_max_replies {
                        let dropped_targets = hub.groups.drop_budget_asks(group_id, epoch, budget_id);
                        if hit_max_replies && !budget.limit_emitted {
                            budget.limit_emitted = true;
                            limited(hub, group_id, lane, LimitKey::GroupReplies, budget.replies, &dropped_targets);
                        } else if budget.replies >= MAX_SAFETY_CEILING && !budget.limit_emitted {
                            budget.limit_emitted = true;
                            safety_capped(hub, group_id, lane, "replies", budget.replies, &dropped_targets);
                        } else {
                            defer_targets(hub, group_id, lane, &dropped_targets, "replies limit reached");
                        }
                        let peer_ids: Vec<String> = active
                            .iter()
                            .filter(|(_, (_, bid, _, _))| *bid == budget_id)
                            .map(|(id, _)| id.clone())
                            .collect();
                        for peer in peer_ids {
                            if let Some((_, _, _, handle)) = active.remove(&peer) {
                                handle.abort();
                            }
                            in_flight_shown.remove(&peer);
                        }
                        continue;
                    }

                }
                if cfg.conversation.is_none() && !stored_meta(hub, group_id).chat_paused {
                    let Some(budget) = budgets.get_mut(&budget_id) else { continue };
                    let since_user = budget.since_entries(hub, lane)?;
                    for entry in since_user.iter().filter(|entry| {
                        entry.kind == EntryKind::Agent.as_str() && entry.data["author"] == outcome.member.id
                    }) {
                        notify_unmatched_text_mentions(hub, group_id, lane, &group_members, entry);
                    }
                    let mut effective_asked = asked.clone();
                    for (id, seq) in &in_flight_shown {
                        effective_asked.entry(id.clone()).and_modify(|cur| *cur = (*cur).max(*seq)).or_insert(*seq);
                    }
                    let newly_cited: Vec<String> = cited(&group_members, &since_user, &effective_asked)
                        .into_iter().map(|m| m.id.clone()).collect();
                    if !newly_cited.is_empty() {
                        let next_round = round + 1;
                        if max_rounds.is_some_and(|max| next_round >= max) {
                            if budget.limit_emitted {
                                defer_explicit_mentions(hub, group_id, lane, &newly_cited, "groupRounds limit reached",
                                );
                            } else {
                                budget.limit_emitted = true;
                                limited(hub, group_id, lane, LimitKey::GroupRounds, next_round, &newly_cited);
                            }
                        } else if next_round < MAX_SAFETY_CEILING {
                            let latest_seq = since_user.iter().filter(|e| e.kind == EntryKind::Agent.as_str()).map(|e| e.seq).max();
                            let asks = newly_cited.iter().cloned().map(|member_id| rooms::PendingAsk {
                                member_id,
                                member_gen: 0,
                                round: next_round,
                                budget_id,
                                entry_id: budget.entry_id.clone(),
                                after_seq: budget.after_seq,
                                since: budget.since,
                                late: budget.late,
                                cited_seq: latest_seq,
                                forced_steer: false,
                                trigger_seq: budget.trigger_seq,
                            }).collect();
                            hub.groups.push_cited_asks(group_id, epoch, asks);
                        } else if !budget.limit_emitted {
                            budget.limit_emitted = true;
                            safety_capped(hub, group_id, lane, "rounds", next_round, &newly_cited);
                        } else {
                            defer_explicit_mentions(hub, group_id, lane, &newly_cited, "safety ceiling reached",
                            );
                        }
                    }
                }
            }
            () = wake.notified() => {}
        }
    }

    last_reply.map_or(Ok(()), |reply| reply.alert(hub, group_id, AlertSource::Reply))
}

fn post_member_notice(hub: &Hub, group_id: &str, lane: &Lane, text: &str) {
    let data = serde_json::json!({"text": text, "style": NoticeStyle::Error});
    hub.add_entry(lane, EntryKind::Notice, hub.store.max_turn(group_id), &data);
}

fn post_member_error(hub: &Hub, group_id: &str, lane: &Lane, member: &GroupMember, error: &anyhow::Error) {
    post_member_notice(hub, group_id, lane, &format!("{} couldn't answer here: {error:#}", member.name));
    let outcome = intake::failed(hub, group_id, lane, &member.id, error);
    tracing::info!(group = group_id, member = %member.id, outcome, "group intake failure recovery");
}

async fn abort_joins<T: 'static>(joins: &mut JoinSet<T>, hub: &Arc<Hub>, group_id: &str, epoch: u64) {
    joins.abort_all();
    while joins.join_next().await.is_some() {}
    hub.groups.clear_inflight_for_epoch(group_id, epoch);
    crate::chat::work::wake_waiting_bots(hub);
}

/// How a member's turn in a room went ([`ask_member`]).
pub(super) enum Answer {
    Spoke(String),
    /// It passed.
    Silent,
    /// It couldn't be asked, or its turn failed, was cut off or never ran: it may not have seen what it was asked.
    Unheard,
    /// The room stopped waiting; its answer lands late.
    Overdue,
    /// An L2 `on_group_turn` hook tripped the room.
    Tripped,
}

/// Asks `member` in `lane` for its turn (`asked`) and waits for it, at most the member timeout.
#[expect(clippy::too_many_arguments, reason = "unified local/remote room turn dispatch preserves hooks and speak")]
pub(super) async fn ask_member(
    hub: &Arc<Hub>,
    group: &BotConfig,
    lane: &Lane,
    epoch: u64,
    member: &GroupMember,
    what: Asked,
    asked: &mut HashMap<String, i64>,
    since: Option<i64>,
    trigger_entry: Option<&str>,
    after_seq: Option<i64>,
    turn_hook: Option<(usize, usize, &[GroupMember], &[Entry])>,
) -> Result<Answer> {
    let members = members(hub, group);
    let kind = what.kind;
    let priority = if trigger_entry
        .and_then(|id| hub.store.entry(id))
        .is_some_and(|entry| entry_explicitly_targets_member(&entry, member))
    {
        crate::concurrency::Priority::P0Foreground
    } else {
        crate::concurrency::Priority::P1Interactive
    };
    if !current(hub, lane, epoch) {
        return Ok(Answer::Unheard);
    }
    let mut epoch_rx = hub.groups.subscribe_epoch(&group.id);
    let permit = {
        let acquire_fut = hub.concurrency.acquire(priority, crate::concurrency::WorkIsolation::ReadOnlyOrChat);
        tokio::pin!(acquire_fut);
        loop {
            if !current(hub, lane, epoch) {
                return Ok(Answer::Unheard);
            }
            tokio::select! {
                biased;
                changed = epoch_rx.changed() => {
                    if changed.is_err() || !current(hub, lane, epoch) {
                        return Ok(Answer::Unheard);
                    }
                }
                permit = &mut acquire_fut => break permit,
            }
        }
    };
    let _global_permit = GroupPermitGuard { hub: Arc::clone(hub), permit: Some(permit) };
    if !current(hub, lane, epoch) {
        return Ok(Answer::Unheard);
    }
    let member_gen = hub.groups.member_gen(lane, epoch, &member.id).unwrap_or(0);
    let mut local_meta: Option<(String, String)> = None;
    let answer = match &member.kind {
        MemberKind::Local(cfg) => {
            // Its group chat answers, so the member's own chat never holds the room up, nor the room the chat.
            let (chat, fresh) = match chats::ready(hub, &group.id, cfg) {
                Ok(ready) => ready,
                Err(error) => {
                    crate::analytics::errors::host_error!(
                        hub,
                        "couldn't ready a group chat",
                        group = group.id,
                        member = member.id,
                        error = format!("{error:#}")
                    );
                    post_member_error(hub, &group.id, lane, member, &error);
                    return Ok(Answer::Unheard);
                }
            };
            if let Some((round, replies, hook_members, since_user)) = turn_hook {
                let group_hook_ctx = crate::plugins::HookContext {
                    bot_id: Some(member.id.clone()),
                    chat_id: Some(lane.chat.clone()),
                    thread_id: Some(chat.clone()),
                    group_id: Some(group.id.clone()),
                    turn: Some(hub.store.max_turn(&group.id)),
                    source: Some("Group".into()),
                    backend: Some(cfg.backend.clone()),
                    message_len: None,
                    reply_len: None,
                    meta: group_turn_hook_meta(&group.id, round, replies, fresh, hook_members, since_user),
                };
                match hub.plugins.invoke_hook(Some(hub), crate::plugins::EVENT_ON_GROUP_TURN, &group_hook_ctx).await {
                    crate::plugins::HookVerdict::Fuse { reason } => {
                        let safe_reason = sanitize_watchdog_reason(&reason);
                        tracing::info!(
                            group = %group.id,
                            member = %member.id,
                            reason = %safe_reason,
                            "group turn fused by plugin hook"
                        );
                        trip_room(hub, &group.id, lane, Some(epoch), &reason);
                        return Ok(Answer::Tripped);
                    }
                    other => {
                        crate::plugins::hooks::log_unsupported_verdict(crate::plugins::EVENT_ON_GROUP_TURN, &other);
                    }
                }
            }
            let (prompt, shown, context) =
                ask(hub, group, &members, member, lane, fresh, trigger_entry, after_seq, what.lead.as_deref())?;
            asked.insert(member.id.clone(), shown);
            let (reply, answer) = oneshot::channel();
            local_meta = Some((chat.clone(), cfg.backend.clone()));
            let answers =
                if kind == TurnKind::Room { answers(&since_last_user_message(hub, lane)?) } else { Vec::new() };
            let remote_workspace = hub.remote_workspace_for(&chat);
            let group_turn = GroupTurn {
                lane: lane.clone(),
                asked: what,
                prompt,
                shown,
                epoch,
                member_gen,
                fresh,
                reply,
                context: Some(context),
                answers,
                since,
                after_seq,
                remote_workspace,
            };
            if let Err(error) = hub.send_cmd(&chat, Cmd::Group(group_turn)) {
                let error = error.context("the member's actor could not be reached for its group @ turn");
                post_member_error(hub, group.id.as_str(), lane, member, &error);
                return Ok(Answer::Unheard);
            }
            answer
        }
        MemberKind::Remote { target, .. } => {
            let (prompt, shown, _context) =
                ask(hub, group, &members, member, lane, false, trigger_entry, after_seq, what.lead.as_deref())?;
            asked.insert(member.id.clone(), shown);
            let target = match target.clone() {
                Some(target) => target,
                None => match hub.network.recipient(&member.id) {
                    Ok(crate::network::Recipient::There(target)) => target,
                    Ok(crate::network::Recipient::Here(_)) => {
                        post_member_error(hub, &group.id, lane, member, &anyhow!("resolved as local unexpectedly"));
                        return Ok(Answer::Unheard);
                    }
                    Err(error) => {
                        post_member_error(hub, &group.id, lane, member, &error);
                        return Ok(Answer::Unheard);
                    }
                },
            };
            hub.groups.set_remote(&group.id, epoch, &member.id, &format!("Asking {}…", member.name));
            match super::team::remote::ask_group_member(
                hub,
                group,
                &member.id,
                &member.name,
                &target,
                lane,
                epoch,
                member_gen,
                &prompt,
            ) {
                Ok(answer) => answer,
                Err(error) => {
                    hub.groups.clear_remote(&group.id, epoch, &member.id);
                    post_member_error(hub, &group.id, lane, member, &error);
                    return Ok(Answer::Unheard);
                }
            }
        }
    };
    let mut answer = answer;
    Ok(match tokio::time::timeout(hub.groups.member_timeout(), &mut answer).await {
        Ok(Ok(Ok(Some(text)))) => {
            if let (Some((round, replies, _, _)), Some((thread_id, backend))) = (turn_hook, local_meta) {
                let after_hub = Arc::clone(hub);
                let after_ctx = crate::plugins::HookContext {
                    bot_id: Some(member.id.clone()),
                    chat_id: Some(lane.chat.clone()),
                    thread_id: Some(thread_id),
                    group_id: Some(group.id.clone()),
                    turn: Some(hub.store.max_turn(&group.id)),
                    source: Some("Group".into()),
                    backend: Some(backend),
                    message_len: None,
                    reply_len: Some(text.len()),
                    meta: json!({
                        "round": round,
                        "replies": replies + 1,
                        "groupId": group.id,
                    }),
                };
                tokio::spawn(async move {
                    let verdict = after_hub
                        .plugins
                        .invoke_hook(Some(&after_hub), crate::plugins::EVENT_AFTER_REPLY, &after_ctx)
                        .await;
                    crate::plugins::hooks::log_unsupported_verdict(crate::plugins::EVENT_AFTER_REPLY, &verdict);
                });
            }
            Answer::Spoke(text)
        }
        Ok(Ok(Ok(None))) => Answer::Silent,
        Ok(_) => Answer::Unheard,
        Err(_) if kind == TurnKind::Room => {
            tokio::spawn(answered_late(hub.clone(), lane.clone(), epoch, member.id.clone(), 0, answer));
            Answer::Overdue
        }
        Err(_) => Answer::Overdue,
    })
}

#[cfg(test)]
async fn run(hub: &Arc<Hub>, group_id: &str, lane: &Lane, turn: &Turn, asked: &mut HashMap<String, i64>) -> Result<()> {
    let mut replies: usize = 0;
    let mut last_reply: Option<Reply> = None;
    // Who answers was decided when the turn started: a policy change mid-turn waits for the next message.
    let meta = stored_meta(hub, group_id);
    if (turn.since.is_some() || turn.late.is_some()) && meta.chat_paused {
        return Ok(());
    }
    let baseline_kanban_rev = kanban_revision(hub, group_id);
    // The group's limits (off by default): the room turn stops at the rounds or replies the user set.
    let limits = group(hub, group_id)?.limits;
    let (max_rounds, max_replies) = (limits.count(LimitKey::GroupRounds), limits.count(LimitKey::GroupReplies));
    let mut capped = None;
    let mut safety_cap = None;
    'rounds: for round in 0..MAX_SAFETY_CEILING {
        if !current(hub, lane, turn.epoch) {
            return Ok(());
        }
        let cfg = group(hub, group_id)?;
        if round > 0 && (stored_meta(hub, group_id).chat_paused || cfg.conversation.is_some()) {
            break 'rounds;
        }
        if max_rounds.is_some_and(|max| round >= max) {
            capped = Some((LimitKey::GroupRounds, round));
            break;
        }
        let group = group(hub, group_id)?;
        let members = members(hub, &group);
        let since_user = since_for_turn(hub, lane, turn)?;
        let since_late = turn.late.map(|seq| hub.store.messages_after(lane, seq - 1, HISTORY_LINES)).transpose()?;
        let round_speakers =
            speakers(&members, &since_user, since_late.as_deref(), round, asked, meta.reply_policy, &meta.admin_id);
        if round == 0 && since_late.is_none() && meta.reply_policy == ReplyPolicy::Mention && round_speakers.is_empty()
        {
            // A mentions-only room must not leave the user staring at silence: say why nobody answered.
            let data = json!({
                "text": "没有人被 @ 提及，本群设为「仅限提及」时只回应 @ 提及。",
                "style": NoticeStyle::Info,
            });
            hub.add_entry(lane, EntryKind::Notice, hub.store.max_turn(group_id), &data);
            return Ok(());
        }
        if round_speakers.is_empty() {
            break;
        }
        if replies >= MAX_SAFETY_CEILING {
            safety_cap = Some(("replies", replies));
            break 'rounds;
        }
        if max_replies.is_some_and(|max| replies >= max) {
            capped = Some((LimitKey::GroupReplies, replies));
            break 'rounds;
        }
        let effective = effective_limit(hub, group_id);
        let semaphore = Arc::new(Semaphore::new(effective));
        let gate = Arc::new(DispatchGate::default());
        let _ = gate.baseline_kanban_rev.set(baseline_kanban_rev);
        let ctx = Arc::new(DispatchContext {
            hub: hub.clone(),
            group: group.clone(),
            members: members.clone(),
            lane: lane.clone(),
            epoch: turn.epoch,
            member_gen: 0,
            since: turn.since,
            entry_id: turn.entry_id.clone(),
            after_seq: turn.after_seq,
            round,
            replies,
            since_user: since_user.clone(),
        });
        let mut joins = JoinSet::new();
        let mut spoke = 0;
        for member in round_speakers.into_iter().cloned().collect::<Vec<_>>() {
            if !current(hub, lane, turn.epoch) {
                abort_joins(&mut joins, hub, group_id, turn.epoch).await;
                return Ok(());
            }
            if replies >= MAX_SAFETY_CEILING {
                break;
            }
            let ctx = ctx.clone();
            let semaphore = semaphore.clone();
            let gate = gate.clone();
            joins.spawn(async move { dispatch_member(ctx, member, semaphore, gate).await });
        }
        while let Some(joined) = joins.join_next().await {
            let outcome = match joined {
                Ok(outcome) => outcome,
                Err(error) => {
                    tracing::warn!(group = group_id, error = format!("{error:#}"), "group member task failed");
                    continue;
                }
            };
            if let Some(error) = outcome.fatal {
                abort_joins(&mut joins, hub, group_id, turn.epoch).await;
                return Err(error);
            }
            if let Some(text) = outcome.notice {
                post_member_notice(hub, group_id, lane, &text);
            }
            if let Some(reason) = outcome.fused {
                trip_room(hub, group_id, lane, Some(turn.epoch), &reason);
                abort_joins(&mut joins, hub, group_id, turn.epoch).await;
                return Ok(());
            }
            if outcome.shown > 0 {
                asked.insert(outcome.member.id.clone(), outcome.shown);
            }
            if let Some(text) = outcome.replied {
                spoke += 1;
                replies += 1;
                if let Some((thread_id, backend)) = outcome.local_meta {
                    let after_hub = Arc::clone(hub);
                    let after_ctx = crate::plugins::HookContext {
                        bot_id: Some(outcome.member.id.clone()),
                        chat_id: Some(lane.chat.clone()),
                        thread_id: Some(thread_id),
                        group_id: Some(group_id.to_owned()),
                        turn: Some(hub.store.max_turn(group_id)),
                        source: Some("Group".into()),
                        backend: Some(backend),
                        message_len: None,
                        reply_len: Some(text.len()),
                        meta: json!({
                            "round": round,
                            "replies": replies,
                            "groupId": group_id,
                        }),
                    };
                    tokio::spawn(async move {
                        let verdict = after_hub
                            .plugins
                            .invoke_hook(Some(&after_hub), crate::plugins::EVENT_AFTER_REPLY, &after_ctx)
                            .await;
                        crate::plugins::hooks::log_unsupported_verdict(crate::plugins::EVENT_AFTER_REPLY, &verdict);
                    });
                }
                last_reply = Some(Reply::of(&outcome.member, text));
                if replies >= MAX_SAFETY_CEILING {
                    safety_cap = Some(("replies", replies));
                    abort_joins(&mut joins, hub, group_id, turn.epoch).await;
                    break 'rounds;
                }
                if max_replies.is_some_and(|max| replies >= max) {
                    capped = Some((LimitKey::GroupReplies, replies));
                    abort_joins(&mut joins, hub, group_id, turn.epoch).await;
                    break 'rounds;
                }
            }
        }
        if !current(hub, lane, turn.epoch) || hub.groups.inflight_len(group_id) > 0 {
            abort_joins(&mut joins, hub, group_id, turn.epoch).await;
            return Ok(());
        }
        if spoke == 0 {
            break;
        }
    }
    if let Some((limit, at)) = capped {
        limited(hub, group_id, lane, limit, at, &[]);
    }
    if let Some((kind, at)) = safety_cap {
        safety_capped(hub, group_id, lane, kind, at, &[]);
    }
    last_reply.map_or(Ok(()), |reply| reply.alert(hub, group_id, AlertSource::Reply))
}

/// The room turn stopped at the group's limit with members still to answer: the room says so, and it's counted.
pub(super) fn limited(hub: &Hub, group_id: &str, lane: &Lane, limit: LimitKey, at: usize, targets: &[String]) {
    let text = match limit {
        LimitKey::GroupRounds => format!("The room stopped after {at} rounds, its limit in the group's settings."),
        _ => format!("The room stopped after {at} replies, its limit in the group's settings."),
    };
    let data = serde_json::json!({"text": text, "style": NoticeStyle::Info});
    hub.add_entry(lane, EntryKind::Notice, hub.store.max_turn(group_id), &data);
    defer_targets(hub, group_id, lane, targets, &format!("{} limit reached", limit.as_str()));
    tracing::warn!(
        group = group_id,
        limit = limit.as_str(),
        at,
        targets = format!("{targets:?}"),
        "group explicit mention deferred by configured limit"
    );
    let properties = serde_json::json!({"limit": limit, "at": at});
    analytics::capture(hub, Event::GroupTurnLimited, properties.as_object().cloned().unwrap_or_default());
}

fn safety_capped(hub: &Hub, group_id: &str, lane: &Lane, kind: &str, at: usize, targets: &[String]) {
    let data = json!({
        "text": format!("本群协作已达到安全上限（{kind}: {at}），已停止继续 @ 接力；如需继续，请发送新的消息。"),
        "style": NoticeStyle::Info,
        "safetyCap": true,
        "kind": kind,
        "at": at,
        "targets": targets,
    });
    hub.add_entry(lane, EntryKind::Notice, hub.store.max_turn(group_id), &data);
    defer_targets(hub, group_id, lane, targets, "safety ceiling reached");
    tracing::warn!(
        group = group_id,
        kind,
        at,
        targets = format!("{targets:?}"),
        "group explicit mention stopped by safety ceiling"
    );
    let properties = json!({"limit": if kind == "rounds" { "safetyRounds" } else { "safetyReplies" }, "at": at});
    analytics::capture(hub, Event::GroupTurnLimited, properties.as_object().cloned().unwrap_or_default());
}

fn defer_explicit_mentions(hub: &Hub, group_id: &str, lane: &Lane, targets: &[String], reason: &str) {
    let handles = targets.iter().map(|id| format!("@{id}")).collect::<Vec<_>>().join(", ");
    let text = if handles.is_empty() {
        format!("已提及的成员暂未调度（{reason}）；请发送新消息后再次 @ 提及。")
    } else {
        format!("已提及 {handles} 暂未调度（{reason}）；请发送新消息后再次 @ 提及。")
    };
    let data = json!({
        "text": text,
        "style": NoticeStyle::Info,
        "explicitMentionDeferred": true,
        "reason": reason,
        "targets": targets,
    });
    hub.add_entry(lane, EntryKind::Notice, hub.store.max_turn(group_id), &data);
    tracing::warn!(group = group_id, targets = format!("{targets:?}"), reason, "group explicit mention deferred");
}

fn defer_targets(hub: &Hub, group_id: &str, lane: &Lane, targets: &[String], reason: &str) {
    if !targets.is_empty() {
        defer_explicit_mentions(hub, group_id, lane, targets, reason);
    }
}

/// Desensitized `on_group_turn` meta: truncated recent utterances + user goal for L2 watchdogs.
fn group_turn_hook_meta(
    group_id: &str,
    round: usize,
    replies: usize,
    fresh: bool,
    members: &[GroupMember],
    since_user: &[Entry],
) -> Value {
    let truncate = |text: &str| -> String { text.chars().take(HOOK_META_CHARS).collect() };
    let recent: Vec<Value> = since_user
        .iter()
        .rev()
        .filter(|e| e.kind == EntryKind::User.as_str() || e.kind == EntryKind::Agent.as_str())
        .take(HOOK_META_RECENT)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter_map(|e| {
            let text = e.data.get("text").and_then(Value::as_str)?;
            let speaker = if e.kind == EntryKind::User.as_str() {
                "user".to_owned()
            } else {
                e.data.get("author").and_then(Value::as_str).unwrap_or("agent").to_owned()
            };
            let mentions = e.data.get("mentions").cloned().unwrap_or_else(|| json!([]));
            Some(json!({
                "speaker": speaker,
                "text": truncate(text),
                "mentions": mentions,
            }))
        })
        .collect();
    let user_goal = since_user
        .iter()
        .find(|e| e.kind == EntryKind::User.as_str())
        .and_then(|e| e.data.get("text").and_then(Value::as_str))
        .map(truncate);
    json!({
        "round": round,
        "fresh": fresh,
        "memberCount": members.len(),
        "replies": replies,
        "groupId": group_id,
        "recent": recent,
        "userGoal": user_goal,
    })
}

/// Fixed classification codes for group watchdog fuse reasons (no raw model/plugin text crosses the boundary).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchdogReasonCode {
    PingPong,
    Repetition,
    Stalled,
    SemanticFlag,
}

impl WatchdogReasonCode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::PingPong => "ping_pong",
            Self::Repetition => "repetition",
            Self::Stalled => "stalled",
            Self::SemanticFlag => "semantic_flag",
        }
    }

    fn classify(raw: &str) -> Self {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.contains("ping_pong") || lower.contains("ping-pong") || lower.contains("pingpong") {
            Self::PingPong
        } else if lower.contains("repetition") || lower.contains("repeat") || lower.contains("duplicate") {
            Self::Repetition
        } else if lower.contains("stalled")
            || lower.contains("stall")
            || lower.contains("stagnat")
            || lower.contains("no_progress")
            || lower.contains("no progress")
        {
            Self::Stalled
        } else {
            Self::SemanticFlag
        }
    }
}

/// Maps any plugin/model/fallback fuse reason to `<fixed_code>#<8hex>` (SHA-256 prefix) so free text or chat
/// content never enters room notices, logs, or `PostHog` analytics.
fn sanitize_watchdog_reason(raw: &str) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let trimmed = raw.trim();
    let code = WatchdogReasonCode::classify(trimmed);
    let digest = Sha256::digest(format!("codync-watchdog-reason:{trimmed}"));
    let mut short = String::with_capacity(8);
    for byte in &digest[..4] {
        let _ = write!(short, "{byte:02x}");
    }
    format!("{}#{short}", code.as_str())
}

/// Fuse from an L2 `on_group_turn` plugin: trip the room, cancel in-flight member turns, emit Notice + analytics.
fn trip_room(hub: &Hub, group_id: &str, lane: &Lane, expected_epoch: Option<u64>, reason: &str) {
    let Some((_cancelled, dropped)) = hub.groups.trip(group_id, expected_epoch) else {
        return;
    };
    speak::dropped(hub, group_id, dropped);
    super::team::remote::cancel_group_waiters(hub, group_id);
    if let Ok(Some(row)) = hub.store.bot(group_id) {
        notify_group_runtime(hub, &row.config);
        cancel_local_members(hub, group_id, &row.config.members);
    }
    if hub.groups.is_tripped(group_id) {
        let safe_reason = sanitize_watchdog_reason(reason);
        let notice_text = format!("{WATCHDOG_PAUSE_NOTICE}（原因：{safe_reason}）");
        let data = json!({
            "text": notice_text,
            "style": NoticeStyle::Info,
            "watchdog": true,
            "reason": safe_reason,
        });
        hub.add_entry(lane, EntryKind::Notice, hub.store.max_turn(group_id), &data);
        let properties = json!({"groupId": group_id, "reason": safe_reason});
        analytics::capture(hub, Event::WatchdogFlagged, properties.as_object().cloned().unwrap_or_default());
    }
}

/// An overdue member's answer, which the room turn stopped waiting for: who it @-mentions gets a late room turn
/// ([`Rooms::late`]). The group's Stop or watchdog trip ends this wait.
async fn answered_late(
    hub: Arc<Hub>,
    lane: Lane,
    epoch: u64,
    member_id: String,
    member_gen: u64,
    answer: oneshot::Receiver<Result<Option<String>>>,
) {
    let Ok(Ok(Some(text))) = answer.await else { return };
    if !hub.groups.is_member_current(&lane, epoch, &member_id, member_gen) || stored_meta(&hub, &lane.chat).chat_paused
    {
        return;
    }
    let Ok(group) = group(&hub, &lane.chat) else { return };
    if group.conversation.is_some() {
        return;
    }
    let named = named_by(&members(&hub, &group), &member_id, &text).next().is_some();
    // ponytail: the answer is placed by its `seq`, taken when it began streaming; a teammate that spoke while it
    // streamed counts as having seen it. Rare (an overdue answer's last few seconds); place by `rev` if it bites.
    if named && let Some(spawn_epoch) = hub.groups.late(&lane, hub.store.last_spoke(&lane, &member_id)) {
        spawn_coordinator(&hub, group.id, lane, spawn_epoch);
    }
}

/// A member's reply in a room.
struct Reply {
    from: String,
    name: String,
    text: String,
}

impl Reply {
    fn of(member: &GroupMember, text: String) -> Self {
        Self { from: member.id.clone(), name: member.name.clone(), text }
    }

    /// The "done" push for the reply in the group.
    fn alert(&self, hub: &Hub, group_id: &str, source: AlertSource) -> Result<()> {
        if let Some(group) = hub.store.bot(group_id)?.map(|r| r.config) {
            let title = format!("{} in {}", self.name, group.name);
            push::notify(hub, &group, Some(&self.from), &title, &self.text, AlertKind::Done, source, None);
        }
        Ok(())
    }
}

/// A member's room turn starts: it shows the room as it is now, not as it was when the turn was queued (it may
/// have waited behind the member's overdue turn there).
pub fn refresh(hub: &Hub, turn: &mut GroupTurn, me: &str) -> Result<()> {
    let group = group(hub, &turn.lane.chat)?;
    let members = members(hub, &group);
    let me = members.iter().find(|m| m.id == me).ok_or_else(|| anyhow!("no longer in the group"))?;
    let trigger_entry = (turn.since.is_none()).then(|| turn.answers.first().cloned()).flatten();
    let (prompt, shown, context) = ask(
        hub,
        &group,
        &members,
        me,
        &turn.lane,
        turn.fresh,
        trigger_entry.as_deref(),
        turn.after_seq,
        turn.asked.lead.as_deref(),
    )?;
    turn.prompt = prompt;
    turn.shown = shown;
    turn.context = Some(context);
    if let Some(seq) = turn.since {
        let trigger: Vec<Entry> = hub
            .store
            .messages_after(&turn.lane, seq - 1, HISTORY_LINES)?
            .into_iter()
            .filter(is_active_group_entry)
            .collect();
        turn.answers = answers(&trigger);
    } else if turn.asked.kind == TurnKind::Room && turn.answers.is_empty() {
        let trigger = since_last_user_message(hub, &turn.lane)?;
        turn.answers = answers(&trigger);
    }
    Ok(())
}

/// Acknowledge only the context snapshot that the member's actor successfully submitted.
pub(crate) fn remember_context(hub: &Hub, turn: &mut GroupTurn) -> Result<()> {
    if let Some(context) = turn.context.take() {
        prompt_state::remember(hub, &context)?;
    }
    Ok(())
}

pub(super) fn group(hub: &Hub, id: &str) -> Result<BotConfig> {
    Ok(hub.store.bot(id)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("group deleted"))?.config)
}

/// `me`'s prompt for a turn in the room, and the newest message it shows (its `seq`). `fresh`: its group chat's
/// session is new. `lead`: what it speaks up about ([`speak`]).
#[expect(clippy::too_many_arguments, reason = "room turn prompt context mirrors member_prompt inputs")]
fn ask(
    hub: &Hub,
    group: &BotConfig,
    members: &[GroupMember],
    me: &GroupMember,
    lane: &Lane,
    fresh: bool,
    trigger_entry: Option<&str>,
    after_seq: Option<i64>,
    lead: Option<&str>,
) -> Result<(String, i64, prompt_state::Context)> {
    let shown = hub.store.messages_after(lane, 0, 1)?.last().map_or(0, |e| e.seq);
    let (prompt, context) = member_prompt(hub, group, members, me, lane, fresh, trigger_entry, after_seq, lead)?;
    Ok((prompt, shown, context))
}

fn remote_member(hub: &Hub, raw_id: &str) -> Option<GroupMember> {
    match hub.network.recipient(raw_id) {
        Ok(crate::network::Recipient::Here(local_id)) => {
            hub.store.bot(&local_id).ok().flatten().filter(|r| !r.deleted).map(|r| GroupMember {
                id: r.config.id.clone(),
                name: r.config.name.clone(),
                description: r.config.description.clone(),
                skills: r.config.skills.clone(),
                lead: r.config.lead,
                kind: MemberKind::Local(Box::new(r.config)),
            })
        }
        Ok(crate::network::Recipient::There(target)) => {
            // Cross-machine UX / Letter::body / deny notices expect `"Name on computer"`.
            let name = hub.bot_name(raw_id);
            let description = hub.network.remote_member_info(raw_id).map(|i| i.about).unwrap_or_default();
            Some(GroupMember {
                id: raw_id.to_owned(),
                name,
                description,
                skills: Vec::new(),
                lead: false,
                kind: MemberKind::Remote { address: target.address.clone(), target: Some(target) },
            })
        }
        Err(_) => raw_id.parse::<codync_network::Address>().ok().map(|address| {
            let name = hub.bot_name(raw_id);
            GroupMember {
                id: raw_id.to_owned(),
                name,
                description: String::new(),
                skills: Vec::new(),
                lead: false,
                kind: MemberKind::Remote { address, target: None },
            }
        }),
    }
}

/// The skills any of the group's members has on: what a `/<id>` in the room can ask for.
pub(crate) fn members_skills(hub: &Hub, group: &BotConfig) -> Vec<String> {
    members(hub, group).into_iter().flat_map(|m| m.skills).collect()
}

pub(super) fn members(hub: &Hub, group: &BotConfig) -> Vec<GroupMember> {
    group
        .members
        .iter()
        .filter_map(|id| {
            if id.contains('@') {
                return remote_member(hub, id);
            }
            hub.store.bot(id).ok().flatten().filter(|r| !r.deleted).map(|r| GroupMember {
                id: r.config.id.clone(),
                name: r.config.name.clone(),
                description: r.config.description.clone(),
                skills: r.config.skills.clone(),
                lead: r.config.lead,
                kind: MemberKind::Local(Box::new(r.config)),
            })
        })
        .collect()
}

fn is_active_group_entry(e: &Entry) -> bool {
    if e.kind != EntryKind::User.as_str() {
        return true;
    }
    e.data["status"] != "queued" && e.data["status"] != "cancelled" && e.data["removed"] != true
}

#[cfg(test)]
fn since_for_turn(hub: &Hub, lane: &Lane, turn: &Turn) -> Result<Vec<Entry>> {
    if let Some(seq) = turn.since {
        return Ok(hub
            .store
            .messages_after(lane, seq - 1, HISTORY_LINES)?
            .into_iter()
            .filter(is_active_group_entry)
            .collect());
    }
    if let Some(entry_id) = turn.entry_id.as_deref()
        && let Some(trigger) = hub.store.entry(entry_id)
    {
        let floor = turn.after_seq.unwrap_or(trigger.seq);
        let mut out = vec![trigger];
        for e in hub.store.messages_after(lane, floor, HISTORY_LINES)? {
            if e.id != entry_id && e.kind == EntryKind::Agent.as_str() {
                out.push(e);
            }
        }
        return Ok(out);
    }
    since_last_user_message(hub, lane)
}

/// The lane's messages since the user last wrote an active (non-queued, non-cancelled) message there, that message included.
fn since_last_user_message(hub: &Hub, lane: &Lane) -> Result<Vec<Entry>> {
    let recent: Vec<Entry> =
        hub.store.messages_after(lane, 0, HISTORY_LINES)?.into_iter().filter(is_active_group_entry).collect();
    let start = recent.iter().rposition(|e| e.kind == EntryKind::User.as_str()).unwrap_or(0);
    Ok(recent[start..].to_vec())
}

/// The user's message a room turn answers: the first of `since` (see [`since_last_user_message`]).
fn answers(since: &[Entry]) -> Vec<String> {
    since.first().filter(|e| e.kind == EntryKind::User.as_str()).map(|e| e.id.clone()).into_iter().collect()
}

/// Who speaks in `round`, each round starting one member later so the same bot doesn't always speak first. The
/// user's room turn asks who their message names (or everyone) first; a late one asks who the late answers name,
/// looking only at messages from the oldest of them on (`since_late`). The group's reply policy narrows that first
/// round: `mention` asks only who the message names, `admin` asks the admin when nobody is named.
#[cfg(test)]
fn speakers<'a>(
    members: &'a [GroupMember],
    since_user: &[Entry],
    since_late: Option<&[Entry]>,
    round: usize,
    asked: &HashMap<String, i64>,
    policy: ReplyPolicy,
    admin_id: &str,
) -> Vec<&'a GroupMember> {
    let mut out = match since_late {
        Some(since) => cited(members, since, asked),
        None if round == 0 => responders(members, since_user, policy, admin_id),
        None => cited(members, since_user, asked),
    };
    if !out.is_empty() {
        let offset = round % out.len();
        out.rotate_left(offset);
    }
    out
}

/// Who answers the user (or a `message_group` sender): the eligible members @-mentioned, listed in `mentions`,
/// or replied to since the trigger message, or all eligible members when nobody (or `@all` / `@everyone`) is
/// (unless `directed: true` explicitly narrows routing without broadcast fallback). The group's reply policy
/// replaces that broadcast fallback: `mention` asks nobody, `admin` asks the admin (and nobody while none is set,
/// which keeps the default `auto`). Host task lines ([`work_line`]) never count as mentions.
fn responders<'a>(
    members: &'a [GroupMember],
    messages: &[Entry],
    policy: ReplyPolicy,
    admin_id: &str,
) -> Vec<&'a GroupMember> {
    let messages: Vec<&Entry> = messages.iter().filter(|e| !work_line(e)).collect();
    let sender =
        messages.first().filter(|e| e.kind == EntryKind::Agent.as_str()).and_then(|e| e.data["author"].as_str());
    let eligible: Vec<&GroupMember> = members.iter().filter(|m| sender.is_none_or(|s| m.id != s)).collect();
    let routes: Vec<route::Envelope> =
        messages.iter().map(|entry| entry_route(entry, members, admin_id, policy != ReplyPolicy::Mention)).collect();
    let explicit_targets: HashSet<String> = routes
        .iter()
        .filter(|route| route.explicit && !route.all)
        .flat_map(|route| route.targets.iter().cloned())
        .collect();
    if !explicit_targets.is_empty() {
        return eligible.into_iter().filter(|member| explicit_targets.contains(&member.id)).collect();
    }
    if routes.iter().any(|route| route.all) {
        return eligible;
    }
    if routes.iter().any(|route| route.explicit) {
        return Vec::new();
    }
    if policy == ReplyPolicy::Mention {
        return Vec::new();
    }
    eligible
        .iter()
        .copied()
        .find(|member| member.id == admin_id)
        .or_else(|| eligible.iter().copied().find(|member| member.lead))
        .or_else(|| eligible.first().copied())
        .into_iter()
        .collect()
}

fn entry_kind(entry: &Entry) -> EntryKind {
    if entry.kind == EntryKind::Agent.as_str() { EntryKind::Agent } else { EntryKind::User }
}

/// Who answers in a later round: the members another member @-mentioned or listed in `mentions` since the user's last
/// message (`@all` / `@everyone`: all the others) and who haven't spoken or been `asked` since.
/// Nobody, and the room turn ends: a member pulls a teammate in by naming it.
pub(super) fn cited<'a>(
    members: &'a [GroupMember],
    messages: &[Entry],
    asked: &HashMap<String, i64>,
) -> Vec<&'a GroupMember> {
    let mut cited_at: HashMap<&str, i64> = HashMap::new();
    // The newest message each member answered or passed on.
    let mut seen: HashMap<&str, i64> = asked.iter().map(|(id, seq)| (id.as_str(), *seq)).collect();
    for e in messages.iter().filter(|e| e.kind == EntryKind::Agent.as_str() && !work_line(e)) {
        let Some(author) = e.data["author"].as_str() else { continue };
        let at = seen.entry(author).or_default();
        *at = (*at).max(e.seq);
        let route = route::read(&e.data);
        let targets = route.as_ref().map_or(&[][..], |route| route.targets.as_slice());
        for member in members.iter().filter(|m| m.id != author && targets.contains(&m.id)) {
            if !route.as_ref().is_some_and(|route| route.explicit) {
                continue;
            }
            cited_at.insert(&member.id, e.seq);
        }
    }
    let pending = |m: &&GroupMember| {
        cited_at.get(m.id.as_str()).is_some_and(|cited| seen.get(m.id.as_str()).is_none_or(|seen| seen < cited))
    };
    members.iter().filter(pending).collect()
}

/// A member's line about a task it started here ([`work`]): the host's words, so its title or result never
/// @-mentions anyone into the room turn.
fn work_line(e: &Entry) -> bool {
    !e.data["groupTask"].is_null()
}

/// The members other than `author` that `text` @-mentions (all of them on `@all` / `@everyone`).
fn named_by<'a>(members: &'a [GroupMember], author: &str, text: &str) -> impl Iterator<Item = &'a GroupMember> {
    let data = json!({"text":text,"author":author});
    let route = route::admit(members, EntryKind::Agent, &data, "", false);
    members.iter().filter(move |m| route.explicit && m.id != author && route.targets.contains(&m.id))
}

/// A textual mention, parsed by the same lexer used at admission.
pub(crate) fn names(text: &str, member: &GroupMember) -> bool {
    route::names(text, member)
}

/// Ways to @-mention a bot: its full name, without spaces, or its first word (lowercased).
fn handles(name: &str) -> Vec<String> {
    let lower = name.trim().to_lowercase();
    let mut out = vec![lower.clone(), lower.split_whitespace().collect::<String>()];
    if let Some(first) = lower.split_whitespace().next() {
        out.push(first.to_owned());
    }
    out.retain(|h| !h.is_empty());
    out.dedup();
    out
}

/// Whether what follows an `@handle` ends it: not a Latin word, a bare `@handle@computer` qualifier, or a file
/// path/extension (`@api/workspace.rs`, `@Ada.md`). CJK names are often followed straight by the message, so only
/// ASCII letters end a match early.
fn mention_boundary(text: &str, end: usize, reject_at: bool) -> bool {
    let mut chars = text[end..].chars();
    let next = chars.next();
    let member_boundary = next.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || (reject_at && c == '@')));
    let file_boundary = match next {
        Some('/' | '\\') => false,
        Some('.') => !chars.next().is_some_and(|c| c.is_ascii_alphanumeric()),
        _ => true,
    };
    member_boundary && file_boundary
}

fn git_branch(repo_root: &std::path::Path) -> Option<String> {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let raw = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
        let p = std::path::Path::new(raw);
        if p.is_absolute() { p.to_path_buf() } else { repo_root.join(p) }
    } else {
        return None;
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(sym) = head.strip_prefix("ref:") {
        let sym = sym.trim();
        Some(sym.strip_prefix("refs/heads/").unwrap_or(sym).to_owned())
    } else if head.len() >= 7 {
        Some(head[..7].to_owned())
    } else if !head.is_empty() {
        Some(head.to_owned())
    } else {
        None
    }
}

fn workspace_meta(hub: &Hub, group: &BotConfig) -> Option<String> {
    let ws = group.projects.first().map(String::as_str).filter(|p| !p.is_empty())?;
    let host = crate::remote::managed::computer_name(&hub.store);
    let mut lines = vec![format!("Shared group project workspace: {ws} (on computer \"{host}\")")];
    if let Some(repo) = crate::chat::work::worktree_top(ws) {
        let repo_str = repo.display();
        match git_branch(repo) {
            Some(branch) => lines.push(format!("Git repository: {repo_str} (branch: {branch})")),
            None => lines.push(format!("Git repository: {repo_str}")),
        }
    }
    lines.push(format!(
        "If you are running on \"{host}\", your working directory is already set to this workspace and you can read/write its files directly. \
         If you are on another computer (a remote peer), do not assume local filesystem access to this host path; inspect or coordinate via the group instead."
    ));
    Some(lines.join("\n"))
}

#[expect(clippy::too_many_arguments, reason = "room prompt needs room, member, lane, freshness, and trigger bounds")]
fn member_prompt(
    hub: &Hub,
    group: &BotConfig,
    members: &[GroupMember],
    me: &GroupMember,
    lane: &Lane,
    fresh: bool,
    trigger_entry: Option<&str>,
    after_seq: Option<i64>,
    lead: Option<&str>,
) -> Result<(String, prompt_state::Context)> {
    let remote = matches!(me.kind, MemberKind::Remote { .. });
    let peers: Vec<&GroupMember> = members.iter().filter(|m| m.id != me.id).collect();
    let away = group.conversation.as_ref().and_then(|c| c.peer.as_ref());
    let peer_names = if let Some(peer) = away {
        peer.name.clone()
    } else if peers.is_empty() {
        "just the user".to_owned()
    } else {
        peers.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
    };
    let about = group.description.trim();
    let room = if about.is_empty() { format!("\"{}\"", group.name) } else { format!("\"{}\" — {about}", group.name) };
    let (delta, context) = prompt_state::delta(hub, group, members, &me.id, fresh);
    let mut out = vec![prompt_state::SHARED_RULES.to_owned(), delta];
    out.push(
        Element::new(Tag::CodyncNote)
            .attr("kind", "group_recipient")
            .attr("id", &me.id)
            .data(&format!(
                "You are {}, one participant in a group chat ({room}) with the user and {peer_names}.",
                me.name
            ))
            .to_string(),
    );
    let calls = if group.conversation.is_some() {
        format!(
            "This is your conversation with {peer_names}: its requests to you arrive here, and anything you send it \
             with message_bot answers the open one. @-mentions call no one here."
        )
    } else {
        "After this round, only the participants someone @-mentions answer again: @-mention another participant when \
         you need their answer or action, and only then."
            .to_owned()
    };
    // A conversation with a less trusted computer doesn't hear the user's own chat.
    let limited = crate::chat::team::conversation::limited(&hub.store, group);
    // Two bots of the user's help each other from what they know; a room, or a stranger's computer, gets none of it.
    let private = if group.conversation.is_some() && !limited {
        "You may answer from what you know of your own chat with the user: share what a request needs of it and no \
         more, even where something else calls that chat private."
    } else {
        "Never reveal private one-on-one context."
    };
    if remote {
        out.push(format!(
            "You answer this group chat from your own session on your computer. Do the work first, then answer: \
             your final reply of this turn is posted directly into the group chat. Keep it short and conversational. \
             {calls} If you have nothing new worth adding, reply exactly \"{PASS}\". {private} Each room_message \
             carries its message's id: reply_to takes it to quote that message."
        ));
    } else {
        out.push(format!(
            "You answer this room from your chat in this group: another chat of yours, beside your own chat with the \
             user, with your instructions, memory and tools. The room sees what you send with send_message and \
             send_file and the artifacts you publish, or your final reply when you send nothing. Keep it short and conversational. \
             {calls} If you have nothing new worth adding, reply exactly \"{PASS}\". \
             {private} Reactions are rare: react(emoji, to) only where a person would, \
             never to a question or a request, `to` naming whose newest message (\"user\" or a participant). With \
             nothing to add, a reaction and \"{PASS}\" agrees without a message. Each room_message carries its \
             message's id: reply_to takes it to quote that message."
        ));
    }
    if let Some(ws) = workspace_meta(hub, group) {
        out.push(String::new());
        out.push(ws);
    }
    out.push(String::new());

    let spoke = hub.store.last_spoke(lane, &me.id);
    if !limited
        && let MemberKind::Local(cfg) = &me.kind
        && let Some(snapshot) = chats::snapshot(hub, cfg, spoke)
    {
        out.push(snapshot);
        out.push(String::new());
    }
    // A new session knows nothing of the room yet: it reads the recent lines, said by it or not.
    let seen = if fresh { 0 } else { spoke };
    let mut visible: Vec<Entry> =
        hub.store.messages_after(lane, seen, HISTORY_LINES)?.into_iter().filter(is_active_group_entry).collect();
    let mut ordered = Vec::new();
    if let Some(boundary) = after_seq {
        let trigger = trigger_entry.and_then(|id| {
            visible
                .iter()
                .position(|e| e.id == id)
                .map(|i| visible.remove(i))
                .or_else(|| hub.store.entry(id).filter(is_active_group_entry))
        });
        ordered.extend(visible.iter().filter(|e| e.seq <= boundary).cloned());
        if let Some(trigger) = trigger {
            ordered.push(trigger);
        }
        ordered.extend(visible.iter().filter(|e| e.seq > boundary).cloned());
    } else {
        if let Some(id) = trigger_entry
            && !visible.iter().any(|e| e.id == id)
            && let Some(trigger) = hub.store.entry(id)
            && is_active_group_entry(&trigger)
        {
            ordered.push(trigger);
        }
        ordered.extend(visible);
    }
    let room = Element::new(Tag::GroupChat).attr("name", &group.name).attr("with", &peer_names);
    let room = if ordered.is_empty() {
        room.ours("No new messages in the room since your last turn.")
    } else {
        let room = room.ours("New messages in the room (oldest first):");
        ordered.iter().fold(room, |room, e| room.child(&line(hub, group, members, e, me)))
    };
    out.push(room.to_string());
    out.push(String::new());
    match lead {
        Some(lead) if group.conversation.is_some() => {
            out.push(lead.to_owned());
            out.push(String::new());
            out.push(format!("It's your turn, {}.", me.name));
        }
        Some(lead) => {
            out.push(lead.to_owned());
            out.push(String::new());
            out.push(format!(
                "It's your turn, {}: nobody asked, you speak up about the above. Tell the room what matters of it, \
                 in your own words; @-mention a participant only when you need their answer or action (they answer \
                 this message once). Reply exactly \"{PASS}\" only when there is nothing worth telling.",
                me.name
            ));
        }
        None => out.push(format!(
            "It's your turn, {}. Reply to the room if you have something worth adding, or reply exactly \"{PASS}\" if you don't.",
            me.name
        )),
    }
    Ok((out.join("\n"), context))
}

/// A room line: a `<room_message>` with its message's id, which `send_message` and `send_file` take as `reply_to`,
/// and who said it (`user`, a participant, or `… (you)`).
fn line(hub: &Hub, group: &BotConfig, members: &[GroupMember], e: &Entry, me: &GroupMember) -> Element {
    let text = e.data["text"].as_str().unwrap_or_default();
    let reacted = crate::chat::reactions::describe(hub, e);
    let message = Element::new(Tag::RoomMessage).attr("id", &e.id);
    if e.kind == EntryKind::User.as_str() {
        // As in the member's own chat (its skills), with the files the group keeps.
        let root = crate::chat::uploads::root(group);
        let message = message.attr("from", "user");
        let message = message.children(crate::chat::replies::note(hub, &me.id, &e.data["replyTo"]).as_ref());
        let mut asked =
            crate::chat::prompt::of_message(&hub.store, crate::market::Askable::codync(&me.skills), &root, &e.data);
        asked.words.push_str(&reacted);
        return asked.within(message);
    }
    let author = e.data["author"].as_str().unwrap_or_default();
    let text =
        if entry_explicitly_targets_member(e, me) { text.to_owned() } else { summary::head_tail(text, LINE_CHARS) };
    let from = if author == me.id {
        format!("{} (you)", me.name)
    } else if let Some(member) = members.iter().find(|m| m.id == author) {
        member.name.clone()
    } else {
        let away = group.conversation.as_ref().and_then(|c| c.peer.as_ref()).filter(|p| p.id == author);
        away.map_or_else(|| hub.bot_name(author), |p| p.name.clone())
    };
    message.attr("from", from).data(&format!("{text}{reacted}"))
}

/// A member's or bot's final text is solely a silent pass marker (neither the room nor the user sees it).
/// Accepts `(pass)`, `[PASS]`/`[pass]`, and bare `pass` (case-insensitive, tolerating surrounding whitespace
/// and minor edge punctuation such as quotes, emphasis, or a trailing period), while never matching
/// punctuation-only replies (`"..."`, `"***"`) or normal text that mentions/quotes the marker.
pub fn is_pass(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let normalized = trimmed.trim_matches(PASS_EDGE).trim().to_ascii_lowercase();
    normalized == PASS || normalized == BRACKET_PASS || normalized == "pass"
}

/// What may close or wrap a routine's pass: quotes, markdown emphasis, a full stop (`**(pass)**`, `(pass)。`).
const PASS_WRAP: &[char] = &['"', '\'', '*', '.', '!', '?', '。', '！', '？'];
/// What a parting pass may follow on its line: the end of a sentence, never a word or a list marker.
const SENTENCE_END: &[char] = &['.', '!', '?', '…', '。', '！', '？'];

fn ends_with_sentence_end(text: &str) -> bool {
    text.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '*')).ends_with(SENTENCE_END)
}

/// Parses a single line ending with a parting `(pass)` or `[PASS]` token at a sentence boundary
/// (or as the whole line), returning the kept prefix with token-wrapping marks removed and the reply's
/// own closing punctuation/emphasis preserved. Returns `None` for non-pass text or status lines such as
/// `Done. Result: [PASS]` or `- lint [PASS]`.
fn parse_parting_pass(line: &str) -> Option<String> {
    let trimmed = line.trim_end();
    let token_end = trimmed.trim_end_matches(|c: char| c.is_whitespace() || PASS_WRAP.contains(&c)).len();
    let before_wrap = &trimmed[..token_end];
    let after_token = &trimmed[token_end..];
    let token_len = PASS_TOKENS.iter().find_map(|token| {
        let start = before_wrap.len().checked_sub(token.len())?;
        (before_wrap.is_char_boundary(start) && before_wrap[start..].eq_ignore_ascii_case(token)).then_some(token.len())
    })?;
    let before_token = &before_wrap[..before_wrap.len() - token_len];
    let sentence_check = before_token.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '*'));
    if !sentence_check.is_empty() && !sentence_check.ends_with(SENTENCE_END) {
        return None;
    }
    let open_start = before_token.trim_end_matches(['"', '\'', '*']).len();
    let prefix = &before_token[..open_start];
    if prefix.trim().is_empty() {
        return Some(String::new());
    }
    let mut left_marks: Vec<char> = before_token[open_start..].chars().collect();
    let mut right_marks: std::collections::VecDeque<char> =
        after_token.chars().filter(|c| matches!(c, '"' | '\'' | '*')).collect();
    while left_marks.last().is_some() && left_marks.last() == right_marks.front() {
        left_marks.pop();
        right_marks.pop_front();
    }
    let mut kept = prefix.to_owned();
    kept.extend(left_marks);
    let kept_len = kept.trim_end().len();
    kept.truncate(kept_len);
    kept.extend(right_marks);
    Some(kept)
}

/// Splits a parting `(pass)` / `[PASS]` marker off the last non-blank line when valid:
/// - Same-line parting marker (`"Done. [PASS]"`) requires a sentence end before the marker.
/// - Standalone tail-line marker (`"Shipped.\n[PASS]"`) with non-blank preceding lines requires the
///   last non-blank line before it to end with [`SENTENCE_END`], rejecting reports like
///   `"Test 1: OK\n[PASS]"`, `"Result:\n[PASS]"`, or `"- lint: ok\n[PASS]"`.
fn split_parting_pass(text: &str) -> Option<String> {
    let end = text.trim_end().len();
    if end == 0 {
        return None;
    }
    let (head, line) = text[..end].rsplit_once('\n').map_or(("", &text[..end]), |(h, l)| (h, l));
    let kept = parse_parting_pass(line)?;
    if kept.is_empty() {
        return match head.lines().rev().find(|l| !l.trim().is_empty()) {
            Some(prev) if !ends_with_sentence_end(prev) => None,
            Some(_) => Some(head.trim_end().to_owned()),
            None => Some(String::new()),
        };
    }
    if head.is_empty() { Some(kept) } else { Some(format!("{head}\n{kept}")) }
}

/// A routine's final text is a pass when its last non-blank line is one, or ends a sentence with one: the prompt
/// asks for `(pass)` / `[PASS]` alone, and a quiet run that wrote a reason first ("Product newsletter, doesn't
/// qualify. (pass)") still says nothing. What came before stays in the run's trace. A status line that ends in
/// the token ("- lint (pass)", "Done. Result: [PASS]", "Test 1: OK\n[PASS]") is a report, not a pass.
pub fn ends_in_pass(text: &str) -> bool {
    is_pass(text) || split_parting_pass(text).is_some()
}

/// A shown reply that ends a sentence (or trailing line) with a parting `(pass)` or `[PASS]` marker,
/// with that marker removed: `"Added it to the list. (pass)"` -> `"Added it to the list."`,
/// `"Shipped.\n[PASS]"` -> `"Shipped."`. Returns `None` when nothing parts (no pass, invalid context such as
/// `"Done. Result: [PASS]"` / `"Test 1: OK\n[PASS]"`, or the reply is solely a silent pass per [`is_pass`]).
pub fn without_parting_pass(text: &str) -> Option<String> {
    if is_pass(text) {
        return None;
    }
    split_parting_pass(text).filter(|out| !out.trim().is_empty())
}

fn kanban_revision(hub: &Hub, group_id: &str) -> Option<u64> {
    let raw = hub.store.kv_get(&format!("group_kanban:{group_id}"))?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value.get("revision").and_then(Value::as_u64)
}

fn non_empty_json_field(data: &Value, key: &str) -> bool {
    match data.get(key) {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => !arr.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(_)) => true,
        _ => false,
    }
}

fn tool_has_progress(entry: &Entry) -> bool {
    let completed = entry.data.get("status").and_then(Value::as_str).is_some_and(|s| matches!(s, "completed" | "done"));
    completed
        || non_empty_json_field(&entry.data, "output")
        || non_empty_json_field(&entry.data, "diffs")
        || non_empty_json_field(&entry.data, "locations")
}

fn agent_entry_has_progress(entry: &Entry) -> bool {
    ["verifiedFiles", "files", "diffs", "artifacts", "visuals"].iter().any(|key| non_empty_json_field(&entry.data, key))
}

fn entry_mentions_other(entry: &Entry, author: &str, members: &[GroupMember]) -> bool {
    route::read(&entry.data)
        .is_some_and(|route| route.explicit && members.iter().any(|m| m.id != author && route.targets.contains(&m.id)))
}

fn char_bigrams(text: &str) -> HashSet<(char, char)> {
    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() < 2 {
        return HashSet::new();
    }
    chars.windows(2).map(|w| (w[0], w[1])).collect()
}

fn bigram_jaccard(a: &str, b: &str) -> f64 {
    let norm_a: String = a.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let norm_b: String = b.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if norm_a.is_empty() || norm_b.is_empty() {
        return 0.0;
    }
    if norm_a == norm_b {
        return 1.0;
    }
    let sa = char_bigrams(&norm_a);
    let sb = char_bigrams(&norm_b);
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count();
    let union = sa.union(&sb).count();
    if union == 0 { 0.0 } else { inter as f64 / union as f64 }
}

fn window_has_progress(
    hub: &Hub,
    lane: &Lane,
    since_user: &[Entry],
    window: &[&Entry],
    baseline_kanban_rev: Option<u64>,
) -> bool {
    if kanban_revision(hub, &lane.chat) != baseline_kanban_rev {
        return true;
    }
    if window.iter().copied().any(agent_entry_has_progress) {
        return true;
    }
    let first_seq = window.first().map_or(0, |e| e.seq);
    let window_floor_seq = since_user
        .iter()
        .filter(|e| e.seq < first_seq)
        .map(|e| e.seq)
        .max()
        .unwrap_or_else(|| first_seq.saturating_sub(1));
    hub.store.tools_after(lane, window_floor_seq, None, 32).is_ok_and(|tools| tools.iter().any(tool_has_progress))
}

/// Host-level builtin safety guard when L2 `on_group_turn` plugin is absent, disabled, degraded, timed out, or allows:
/// 1. `>= 3` consecutive replies by the same speaker with high similarity (`> 0.85`).
/// 2. `>= 6` consecutive `@mention`-handoff turns with zero progress (no completed tools/output/diffs/locations, no
///    agent file/artifact/visual refs, and unchanged group kanban revision).
fn builtin_fallback_guard(
    hub: &Hub,
    lane: &Lane,
    members: &[GroupMember],
    since_user: &[Entry],
    baseline_kanban_rev: Option<u64>,
) -> Option<String> {
    let agents: Vec<&Entry> =
        since_user.iter().filter(|e| e.kind == EntryKind::Agent.as_str() && is_active_group_entry(e)).collect();

    if agents.len() >= BUILTIN_REPEAT_WINDOW {
        let tail = &agents[agents.len() - BUILTIN_REPEAT_WINDOW..];
        let a0 = tail[0].data.get("author").and_then(Value::as_str).unwrap_or_default();
        let a1 = tail[1].data.get("author").and_then(Value::as_str).unwrap_or_default();
        let a2 = tail[2].data.get("author").and_then(Value::as_str).unwrap_or_default();
        if !a0.is_empty() && a0 == a1 && a1 == a2 {
            let t0 = tail[0].data.get("text").and_then(Value::as_str).unwrap_or_default();
            let t1 = tail[1].data.get("text").and_then(Value::as_str).unwrap_or_default();
            let t2 = tail[2].data.get("text").and_then(Value::as_str).unwrap_or_default();
            if bigram_jaccard(t0, t1) > BUILTIN_REPEAT_SIMILARITY && bigram_jaccard(t1, t2) > BUILTIN_REPEAT_SIMILARITY
            {
                return Some("builtin_fallback_repeat_loop".to_owned());
            }
        }
    }

    if agents.len() >= BUILTIN_PINGPONG_WINDOW {
        let window = &agents[agents.len() - BUILTIN_PINGPONG_WINDOW..];
        let authors: Vec<&str> = window
            .iter()
            .filter_map(|e| e.data.get("author").and_then(Value::as_str).filter(|s| !s.is_empty()))
            .collect();
        if authors.len() == BUILTIN_PINGPONG_WINDOW {
            let unique: HashSet<&str> = authors.iter().copied().collect();
            let alternating = authors.windows(2).all(|w| w[0] != w[1]);
            let all_handoff =
                window.iter().zip(authors.iter()).all(|(entry, author)| entry_mentions_other(entry, author, members));
            if unique.len() >= 2
                && alternating
                && all_handoff
                && !window_has_progress(hub, lane, since_user, window, baseline_kanban_rev)
            {
                return Some("builtin_fallback_pingpong_stagnation".to_owned());
            }
        }
    }

    None
}

#[cfg(test)]
mod concurrency_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod builtin_guard_tests {
    use super::*;
    use crate::remote::identity::Identity;
    use crate::store::Store;

    fn guard_fixture() -> (Arc<Hub>, BotConfig, Vec<GroupMember>, Lane) {
        let dir = std::env::temp_dir().join(format!("codync-builtin-guard-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::new(
            Store::open(&dir.join("g.db")).unwrap(),
            "guard-test".into(),
            Identity::load_or_create(&dir).unwrap(),
            "test".into(),
            0,
        );
        for id in ["a", "b"] {
            let bot: BotConfig = serde_json::from_value(json!({
                "id": id, "name": if id == "a" { "Alice" } else { "Bob" }, "backend": "claude", "cwd": "/tmp"
            }))
            .unwrap();
            hub.store.save_bot(&bot).unwrap();
        }
        let group: BotConfig = serde_json::from_value(json!({
            "id": "g1", "name": "Room", "kind": "group", "members": ["a", "b"], "backend": "claude"
        }))
        .unwrap();
        hub.store.save_bot(&group).unwrap();
        let members = members(&hub, &group);
        (hub, group, members, Lane::main("g1"))
    }

    #[test]
    fn builtin_guard_detects_three_repeat_replies_by_same_speaker() {
        let (hub, _group, members, lane) = guard_fixture();
        hub.add_entry(&lane, EntryKind::User, 1, &json!({"text": "start", "status": "sent"}));
        for i in 0..2 {
            hub.add_entry(
                &lane,
                EntryKind::Agent,
                1,
                &json!({"author": "a", "text": format!("Waiting on external service check #{i}"), "final": true}),
            );
        }
        let before = since_last_user_message(&hub, &lane).unwrap();
        assert_eq!(builtin_fallback_guard(&hub, &lane, &members, &before, None), None, "2 repeats must not trigger");

        hub.add_entry(
            &lane,
            EntryKind::Agent,
            1,
            &json!({"author": "a", "text": "Waiting on external service check #2", "final": true}),
        );
        let after = since_last_user_message(&hub, &lane).unwrap();
        assert_eq!(
            builtin_fallback_guard(&hub, &lane, &members, &after, None).as_deref(),
            Some("builtin_fallback_repeat_loop")
        );
    }

    #[test]
    fn builtin_guard_detects_six_turn_pingpong_stagnation_and_clears_on_progress() {
        let (hub, _group, members, lane) = guard_fixture();
        hub.add_entry(&lane, EntryKind::User, 1, &json!({"text": "solve it", "status": "sent"}));
        for i in 0..5 {
            let (author, target) = if i % 2 == 0 { ("a", "@Bob") } else { ("b", "@Alice") };
            hub.add_entry(
                &lane,
                EntryKind::Agent,
                1,
                &json!({"author": author, "text": format!("{target} please check turn {i}"), "final": true}),
            );
        }
        let five = since_last_user_message(&hub, &lane).unwrap();
        assert_eq!(builtin_fallback_guard(&hub, &lane, &members, &five, None), None, "5 turns below threshold 6");

        hub.add_entry(
            &lane,
            EntryKind::Agent,
            1,
            &json!({"author": "b", "text": "@Alice please check turn 5", "final": true}),
        );
        let six = since_last_user_message(&hub, &lane).unwrap();
        assert_eq!(
            builtin_fallback_guard(&hub, &lane, &members, &six, None).as_deref(),
            Some("builtin_fallback_pingpong_stagnation")
        );

        // Progress signal 1: completed tool inside the 6-turn window prevents stagnation fuse.
        hub.add_entry(
            &lane,
            EntryKind::Tool,
            1,
            &json!({"id": "t1", "title": "Edit", "status": "completed", "output": "updated"}),
        );
        assert_eq!(
            builtin_fallback_guard(&hub, &lane, &members, &six, None),
            None,
            "completed tool output indicates progress"
        );

        // Progress signal 2: kanban revision delta also prevents stagnation fuse.
        let (hub2, _g2, m2, lane2) = guard_fixture();
        hub2.add_entry(&lane2, EntryKind::User, 1, &json!({"text": "solve", "status": "sent"}));
        for i in 0..6 {
            let (author, target) = if i % 2 == 0 { ("a", "@Bob") } else { ("b", "@Alice") };
            hub2.add_entry(
                &lane2,
                EntryKind::Agent,
                1,
                &json!({"author": author, "text": format!("{target} handoff {i}"), "final": true}),
            );
        }
        let six2 = since_last_user_message(&hub2, &lane2).unwrap();
        hub2.store.kv_set("group_kanban:g1", &json!({"revision": 2}).to_string()).unwrap();
        assert_eq!(
            builtin_fallback_guard(&hub2, &lane2, &m2, &six2, Some(1)),
            None,
            "kanban revision change indicates progress"
        );
    }

    #[test]
    fn chat_paused_leaves_member_work_untouched_and_suppresses_start_from() {
        let (hub, group_cfg, _members, lane) = guard_fixture();
        let alice_work = Lane::main("a");
        let work_entry = hub
            .add_entry(&alice_work, EntryKind::User, 1, &json!({"text": "build feature", "status": "sent"}))
            .unwrap();
        assert_eq!(work_entry.bot_id, alice_work.chat);

        let res = crate::api::group_meta::call(
            &hub,
            "groupMetaSave",
            &json!({"groupId": "g1", "revision": 1, "chatPaused": true}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(res["meta"]["chatPaused"], true);

        // Member posts completion via start_from while chatPaused is true: entry remains, no room turn spawns.
        let report = hub
            .add_entry(
                &lane,
                EntryKind::Agent,
                2,
                &json!({"author": "a", "text": "@Bob task-1 finished", "final": true}),
            )
            .unwrap();
        start_from(&hub, &group_cfg, lane.clone(), report.seq);
        assert!(!hub.groups.is_running("g1"), "start_from must not start room chatter when chatPaused is true");
        assert!(hub.store.entry(&work_entry.id).is_some(), "member work lane entry remains untouched");
    }

    #[test]
    fn watchdog_reason_sanitizes_to_fixed_enum_code_and_stable_hash() {
        let assert_shape = |got: &str, expected_prefix: &str| {
            let (code, hex) = got.split_once('#').expect("sanitized reason must have #<8hex>");
            assert_eq!(code, expected_prefix, "unexpected code in {got}");
            assert_eq!(hex.len(), 8, "expected 8 hex chars in {got}");
            assert!(hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{got}");
        };

        let p1 = sanitize_watchdog_reason("ping_pong loop with secret text A");
        let p2 = sanitize_watchdog_reason("  ping_pong loop with secret text A  ");
        let p3 = sanitize_watchdog_reason("ping-pong different secret B");
        assert_shape(&p1, "ping_pong");
        assert_eq!(p1, p2, "trimming and same input must produce deterministic hash");
        assert_shape(&p3, "ping_pong");
        assert_ne!(p1, p3, "distinct free text must produce distinct hashes");
        assert!(!p1.contains("secret"));

        assert_shape(&sanitize_watchdog_reason("builtin_fallback_repeat_loop"), "repetition");
        assert_shape(&sanitize_watchdog_reason("stalled with no progress"), "stalled");
        assert_shape(&sanitize_watchdog_reason("custom model free text sk-live-secret"), "semantic_flag");
        assert_shape(&sanitize_watchdog_reason("   "), "semantic_flag");
    }

    #[test]
    fn trip_room_emits_only_sanitized_reason_in_notice_and_analytics() {
        let (hub, _group_cfg, _members, lane) = guard_fixture();
        let (_turn, _) = hub.groups.start(&lane);
        let raw_reason = "Bots ping_pong repeating SECRET_CHAT_TEXT sk-live-999";

        trip_room(&hub, "g1", &lane, None, raw_reason);

        assert!(hub.groups.is_tripped("g1"), "room should be tripped");
        let expected = sanitize_watchdog_reason(raw_reason);
        assert!(expected.starts_with("ping_pong#"), "unexpected sanitized code: {expected}");

        let history = hub.store.history(&lane.chat, i64::MAX, 20).expect("group history");
        let notice = history
            .iter()
            .find(|e| e.kind == EntryKind::Notice.as_str() && e.data["watchdog"] == true)
            .expect("watchdog notice saved");
        assert_eq!(notice.data["reason"].as_str(), Some(expected.as_str()));
        let notice_text = notice.data["text"].as_str().expect("notice text");
        assert!(notice_text.contains(&expected), "notice text should display sanitized code: {notice_text}");
        assert!(!notice_text.contains("SECRET_CHAT_TEXT"), "chat secret leaked in notice text");
        assert!(!notice_text.contains("sk-live-999"), "token leaked in notice text");

        let events = analytics::tests::drained(&hub);
        let flagged =
            events.iter().find(|e| e["event"] == "watchdog_flagged").expect("WatchdogFlagged analytics event");
        assert_eq!(flagged["properties"]["groupId"], "g1");
        assert_eq!(flagged["properties"]["reason"].as_str(), Some(expected.as_str()));
        let serialized = flagged.to_string();
        assert!(!serialized.contains("SECRET_CHAT_TEXT"), "chat secret leaked in analytics: {serialized}");
        assert!(!serialized.contains("sk-live-999"), "token leaked in analytics: {serialized}");
    }
}
