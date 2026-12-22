//! Bot messages to and from the user's other computers, over codync-network. A request is a
//! letter to a bot's address (`reviewer@desk`); its outcome is a letter back that names the
//! request in `reply_to`, with `meta.codync` saying how it ended. Agents that aren't Codync bots
//! (a Claude Code session, a terminal) use the same letters, and a bot's request to a session on
//! this computer waits here too, for that session's answer.

use super::{
    Back, BotReply, End, Exchange, MAX_MESSAGE_BYTES, MessageLifetime, REQUEST_QUOTE_BYTES, RequestStatus, STOPPED,
    Side, check_request, finish_entry, request_prompt_with_relay, visible_bot,
};
use crate::LockExt;
use crate::agent::bot::{Cmd, NoticeStyle};
use crate::analytics::NetworkStage;
use crate::chat::work::thread_reply::Asker;
use crate::hub::Hub;
use crate::network::Target;
use crate::network::sessions::{Mail, Session};
use crate::store::{BotConfig, EntryKind, Lane, Store, now_ms};
use anyhow::{Context, Result, anyhow, bail};
use codync_agent::acp::truncate;
use codync_network::AgentKind;
use codync_network::{Address, Letter, Message, Node, Sent};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const OUTBOX: &str = "outbox.reply.";
const REQUEST_OUTBOX: &str = "outbox.request.";
const SEEN: &str = "inbox.seen.";
const WAITING_REMOTE: &str = "waiting.remote.";
const PUMP_EVERY: Duration = Duration::from_secs(30);
/// How many settled remote requests `Waiting` remembers for idempotent duplicate/late handling.
const REMOTE_ENDED_KEPT: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum HeartbeatStage {
    Received = 1,
    Queued = 2,
    Running = 3,
}

impl HeartbeatStage {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Received => "received",
            Self::Queued => "queued",
            Self::Running => "running",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StageHeartbeat {
    pub(super) stage: Option<HeartbeatStage>,
    pub(super) raw_stage: String,
    pub(super) seq: u64,
    pub(super) at_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CancelCaller<'a> {
    LocalUser,
    Bot(&'a str),
    #[cfg_attr(not(test), expect(dead_code, reason = "reserved for assistant/session callers"))]
    Asker(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CodyncMeta {
    Heartbeat(StageHeartbeat),
    Terminal(RequestStatus),
    Cancel { request_id: Option<String> },
    LegacyReply,
}

fn is_terminal(status: RequestStatus) -> bool {
    matches!(status, RequestStatus::Completed | RequestStatus::Failed | RequestStatus::Cancelled)
}

fn supports_ack(meta: Option<&Value>) -> bool {
    let Some(meta) = meta else { return false };
    meta.get("codync").and_then(|v| v.get("ack")).and_then(Value::as_u64).is_some_and(|v| v >= 1)
        || meta.get("codyncAck").and_then(Value::as_u64).is_some_and(|v| v >= 1)
}

fn parse_codync_meta(meta: Option<&Value>) -> CodyncMeta {
    let Some(codync) = meta.and_then(|m| m.get("codync")) else {
        return CodyncMeta::LegacyReply;
    };
    if codync.is_string() {
        return match serde_json::from_value::<RequestStatus>(codync.clone()) {
            Ok(status) if is_terminal(status) => CodyncMeta::Terminal(status),
            Ok(RequestStatus::Queued) => CodyncMeta::Heartbeat(StageHeartbeat {
                stage: Some(HeartbeatStage::Queued),
                raw_stage: "queued".into(),
                seq: 0,
                at_ms: None,
            }),
            Ok(RequestStatus::Sent) => CodyncMeta::Heartbeat(StageHeartbeat {
                stage: Some(HeartbeatStage::Running),
                raw_stage: "running".into(),
                seq: 0,
                at_ms: None,
            }),
            _ => CodyncMeta::LegacyReply,
        };
    }
    if let Some(obj) = codync.as_object() {
        if let Some(status_val) = obj.get("status")
            && let Ok(status) = serde_json::from_value::<RequestStatus>(status_val.clone())
            && is_terminal(status)
        {
            return CodyncMeta::Terminal(status);
        }
        let is_cancel = obj.get("action").and_then(Value::as_str).is_some_and(|a| a.eq_ignore_ascii_case("cancel"))
            || obj.get("type").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("cancel"))
            || obj.get("cancel").and_then(Value::as_bool) == Some(true);
        if is_cancel {
            let request_id = obj
                .get("requestId")
                .or_else(|| obj.get("request_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            return CodyncMeta::Cancel { request_id };
        }
        if let Some(raw_stage) = obj.get("stage").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            let stage = match raw_stage {
                "received" | "accepted" => Some(HeartbeatStage::Received),
                "queued" => Some(HeartbeatStage::Queued),
                "running" | "executing" => Some(HeartbeatStage::Running),
                _ => None,
            };
            let seq = obj.get("seq").and_then(Value::as_u64).unwrap_or(0);
            let at_ms = obj.get("atMs").and_then(Value::as_i64);
            return CodyncMeta::Heartbeat(StageHeartbeat { stage, raw_stage: raw_stage.to_owned(), seq, at_ms });
        }
    }
    CodyncMeta::LegacyReply
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OutboxStatus {
    Pending,
    Inflight,
    Sent,
    Dead,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct OutboxRow {
    letter_id: String,
    network: String,
    from: String,
    to: String,
    body: String,
    reply_to: String,
    outcome: RequestStatus,
    hops: u8,
    status: OutboxStatus,
    attempts: u32,
    next_at_ms: i64,
    created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requester_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay: Option<super::relay::RelayContext>,
}

fn outbox_key(reply_to: &str) -> String {
    format!("{OUTBOX}{reply_to}")
}

fn seen_key(id: &str) -> String {
    format!("{SEEN}{id}")
}

fn waiting_remote_key(id: &str) -> String {
    format!("{WAITING_REMOTE}{id}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RemoteWaiter {
    pub(crate) sender_bot_id: String,
    pub(crate) entry_id: String,
    pub(crate) peer: String,
    pub(crate) quote: String,
    pub(crate) hops: u8,
    #[serde(rename = "createdAt")]
    pub(crate) created_at: i64,
    pub(crate) until: Option<i64>,
}

fn save_remote_waiter(store: &Store, id: &str, waiter: &RemoteWaiter) -> Result<()> {
    store.kv_set(&waiting_remote_key(id), &serde_json::to_string(waiter)?)
}

fn load_remote_waiter(store: &Store, id: &str) -> Option<RemoteWaiter> {
    store.kv_get(&waiting_remote_key(id)).and_then(|raw| serde_json::from_str(&raw).ok())
}

pub(super) fn restore_remote_waiters(hub: &Arc<Hub>) {
    let now = now_ms();
    for key in hub.store.kv_prefix(WAITING_REMOTE) {
        let Some(id) = key.strip_prefix(WAITING_REMOTE) else { continue };
        let Some(raw) = hub.store.kv_get(&key) else { continue };
        let Ok(saved) = serde_json::from_str::<RemoteWaiter>(&raw) else { continue };
        let row = load_request(&hub.store, id);
        let is_child_relay = row.as_ref().and_then(|r| r.relay.as_ref()).is_some_and(|r| r.depth > 1);
        if is_child_relay {
            let _ = hub.store.kv_delete(&key);
            update_request(&hub.store, id, RequestStatus::Failed, OutboxStatus::Dead);
            if super::conversation::record(hub, &saved.entry_id).is_some() {
                super::conversation::finish(hub, &saved.entry_id, &End::Failed(crate::store::INTERRUPTED), false);
            } else {
                finish_entry(hub, &saved.entry_id, RequestStatus::Failed, crate::store::INTERRUPTED, None, None);
            }
            continue;
        }
        if saved.until.is_some_and(|until| until <= now) || now - saved.created_at > SESSION_WAIT_MS {
            let _ = hub.store.kv_delete(&key);
            continue;
        }
        let origin = super::conversation::record(hub, &saved.entry_id).and_then(|r| r.origin);
        hub.waiting.insert(
            id.to_owned(),
            Waiter {
                to: ReplyTo::Bot { id: saved.sender_bot_id.clone(), entry: saved.entry_id.clone(), origin },
                quote: saved.quote,
                peer: saved.peer,
                session: None,
                hops: saved.hops,
                until: saved.until,
                stage: None,
                stage_seq: 0,
                last_heartbeat_ms: None,
                requester_id: Some(saved.sender_bot_id.clone()),
                remote_route: row.and_then(|r| r.to.parse::<Address>().ok().map(|to| (r.network, r.from, to))),
                cancel_requested: false,
            },
        );
    }
}

fn save_outbox(store: &Store, reply_to: &str, row: &OutboxRow) -> Result<()> {
    store.kv_set(&outbox_key(reply_to), &serde_json::to_string(row)?)
}

fn load_outbox(store: &Store, reply_to: &str) -> Option<OutboxRow> {
    store.kv_get(&outbox_key(reply_to)).and_then(|raw| serde_json::from_str(&raw).ok())
}

fn request_key(id: &str) -> String {
    format!("{REQUEST_OUTBOX}{id}")
}

#[cfg(test)]
fn record_request(store: &Store, network: &str, letter: &Letter) -> Result<()> {
    record_request_for(store, network, letter, None, None)
}

fn record_request_for(
    store: &Store,
    network: &str,
    letter: &Letter,
    requester_id: Option<&str>,
    relay: Option<&super::relay::RelayContext>,
) -> Result<()> {
    let now = now_ms();
    store.kv_set(
        &request_key(&letter.id),
        &serde_json::to_string(&OutboxRow {
            letter_id: letter.id.clone(),
            network: network.to_owned(),
            from: letter.from.clone(),
            to: letter.to.to_string(),
            body: letter.body.clone(),
            reply_to: letter.id.clone(),
            outcome: RequestStatus::Queued,
            hops: letter.hops,
            status: OutboxStatus::Pending,
            attempts: 0,
            next_at_ms: now,
            created_at: now,
            requester_id: requester_id.map(str::to_owned),
            relay: relay.cloned(),
        })?,
    )
}

fn load_request(store: &Store, id: &str) -> Option<OutboxRow> {
    store.kv_get(&request_key(id)).and_then(|raw| serde_json::from_str(&raw).ok())
}

fn is_request_terminal(store: &Store, id: &str) -> bool {
    load_request(store, id).is_some_and(|row| is_terminal(row.outcome))
}

fn update_request(store: &Store, id: &str, outcome: RequestStatus, status: OutboxStatus) {
    let Some(mut row) = load_request(store, id) else { return };
    if is_terminal(row.outcome) {
        return;
    }
    if row.outcome == RequestStatus::Sent && outcome == RequestStatus::Queued {
        return;
    }
    row.outcome = outcome;
    row.status = status;
    if let Err(error) = store.kv_set(&request_key(id), &serde_json::to_string(&row).unwrap_or_default()) {
        tracing::warn!(request = id, error = format!("{error:#}"), "couldn't update a request ledger row");
    }
}

fn pump_delay_ms() -> i64 {
    i64::try_from(PUMP_EVERY.as_millis()).unwrap_or(i64::MAX)
}

fn record_reply(store: &Store, to: &Return, body: &str, status: RequestStatus, hops: u8) -> Result<bool> {
    let now = now_ms();
    if let Some(row) = load_outbox(store, &to.request)
        && row.status != OutboxStatus::Dead
    {
        return Ok(false);
    }
    save_outbox(
        store,
        &to.request,
        &OutboxRow {
            letter_id: format!("{}-reply", to.request),
            network: to.network.clone(),
            from: to.from.clone(),
            to: to.to.to_string(),
            body: body.to_owned(),
            reply_to: to.request.clone(),
            outcome: status,
            hops,
            status: OutboxStatus::Pending,
            attempts: 0,
            next_at_ms: now,
            created_at: now,
            requester_id: None,
            relay: None,
        },
    )?;
    Ok(true)
}

fn mark_sent(store: &Store, reply_to: &str) {
    if let Some(mut row) = load_outbox(store, reply_to) {
        row.status = OutboxStatus::Sent;
        let _ = save_outbox(store, reply_to, &row);
    }
}

fn send_failed(store: &Store, reply_to: &str) {
    if let Some(mut row) = load_outbox(store, reply_to) {
        row.status = OutboxStatus::Pending;
        row.attempts = row.attempts.saturating_add(1);
        row.next_at_ms = now_ms() + pump_delay_ms();
        let _ = save_outbox(store, reply_to, &row);
    }
}

fn letter_for(row: &OutboxRow) -> Letter {
    let to = row.to.parse::<Address>().expect("ledger addresses are written from Address");
    let mut letter = Letter::new(row.from.clone(), to, row.body.clone()).hops(row.hops);
    letter.id.clone_from(&row.letter_id);
    letter.reply_to = Some(row.reply_to.clone());
    letter.meta = Some(json!({"codync": row.outcome}));
    letter
}

fn claim_outbox(store: &Store, reply_to: &str) -> Option<OutboxRow> {
    let mut row = load_outbox(store, reply_to)?;
    if !matches!(row.status, OutboxStatus::Pending | OutboxStatus::Inflight) || row.next_at_ms > now_ms() {
        return None;
    }
    row.status = OutboxStatus::Inflight;
    row.next_at_ms = now_ms() + pump_delay_ms();
    save_outbox(store, reply_to, &row).ok()?;
    Some(row)
}

fn save_request(store: &Store, id: &str, row: &OutboxRow) -> Result<()> {
    store.kv_set(&request_key(id), &serde_json::to_string(row)?)
}

fn request_letter_for(row: &OutboxRow) -> Letter {
    let to = row.to.parse::<Address>().expect("ledger addresses are written from Address");
    let mut letter = Letter::new(row.from.clone(), to, row.body.clone()).hops(row.hops);
    letter.id.clone_from(&row.letter_id);
    letter.reply_to = None;
    letter.meta = row.relay.as_ref().map(|relay| json!({"codync": {"ack": 1, "relay": relay}}));
    letter
}

fn claim_request(store: &Store, id: &str) -> Option<OutboxRow> {
    let mut row = load_request(store, id)?;
    if row.outcome != RequestStatus::Queued
        || !matches!(row.status, OutboxStatus::Pending | OutboxStatus::Inflight)
        || row.next_at_ms > now_ms()
    {
        return None;
    }
    row.status = OutboxStatus::Inflight;
    row.next_at_ms = now_ms() + pump_delay_ms();
    save_request(store, id, &row).ok()?;
    Some(row)
}

fn request_send_failed(store: &Store, id: &str) {
    if let Some(mut row) = load_request(store, id)
        && row.outcome == RequestStatus::Queued
        && row.status != OutboxStatus::Dead
    {
        row.status = OutboxStatus::Pending;
        row.attempts = row.attempts.saturating_add(1);
        row.next_at_ms = now_ms() + pump_delay_ms();
        let _ = save_request(store, id, &row);
    }
}

fn mark_request_dead(store: &Store, id: &str) {
    if let Some(mut row) = load_request(store, id) {
        row.status = OutboxStatus::Dead;
        let _ = save_request(store, id, &row);
    }
}

/// Sends every pending reply and queued request (reusing its original `letter_id` so the receiver
/// deduplicates via `seen.<id>`) that the previous host process or offline peer left un-delivered.
pub(crate) async fn pump_loop(hub: Arc<Hub>) {
    let mut timer = tokio::time::interval(PUMP_EVERY);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        pump(&hub).await;
    }
}

pub(super) async fn pump(hub: &Arc<Hub>) {
    if hub.store.kv_get("outbox.disabled").as_deref() == Some("1") {
        return;
    }
    if let Err(error) = super::delegation::pump(hub).await {
        tracing::warn!(error = format!("{error:#}"), "couldn't pump group delegations");
    }
    let now = now_ms();
    for key in hub.store.kv_prefix(OUTBOX) {
        let Some(reply_to) = key.strip_prefix(OUTBOX) else { continue };
        let Some(row) = claim_outbox(&hub.store, reply_to) else { continue };
        if now - row.created_at > SESSION_WAIT_MS {
            if let Some(mut dead) = load_outbox(&hub.store, reply_to) {
                dead.status = OutboxStatus::Dead;
                let _ = save_outbox(&hub.store, reply_to, &dead);
            }
            continue;
        }
        if row.to.parse::<Address>().is_err() {
            send_failed(&hub.store, reply_to);
            continue;
        }
        let Ok(slot) = hub.network.slot(Some(&row.network)) else {
            send_failed(&hub.store, reply_to);
            continue;
        };
        let letter = letter_for(&row);
        match slot.node.send(letter).await {
            Ok(_) => mark_sent(&hub.store, reply_to),
            Err(_) => send_failed(&hub.store, reply_to),
        }
    }
    for key in hub.store.kv_prefix(REQUEST_OUTBOX) {
        let Some(id) = key.strip_prefix(REQUEST_OUTBOX) else { continue };
        let Some(row) = claim_request(&hub.store, id) else { continue };
        if row.relay.as_ref().is_some_and(|r| r.depth > 1)
            || now - row.created_at > SESSION_WAIT_MS
            || row.to.parse::<Address>().is_err()
        {
            mark_request_dead(&hub.store, id);
            continue;
        }
        let Ok(slot) = hub.network.slot(Some(&row.network)) else {
            request_send_failed(&hub.store, id);
            continue;
        };
        let letter = request_letter_for(&row);
        match slot.node.send(letter).await {
            Ok(Sent::Delivered) => {
                update_request(&hub.store, id, RequestStatus::Sent, OutboxStatus::Sent);
                if let Some(saved) = load_remote_waiter(&hub.store, id)
                    && super::conversation::record(hub, &saved.entry_id).is_some()
                {
                    super::conversation::started(hub, &saved.entry_id);
                }
            }
            Ok(Sent::Queued) => request_send_failed(&hub.store, id),
            Err(error) => {
                update_request(&hub.store, id, RequestStatus::Failed, OutboxStatus::Dead);
                if let Some(saved) = load_remote_waiter(&hub.store, id) {
                    let _ = fail_request(hub, id, &saved.entry_id, error);
                }
            }
        }
    }
}

fn already_seen(store: &Store, id: &str) -> bool {
    store.kv_get(&seen_key(id)).is_some()
}

fn mark_seen(store: &Store, id: &str) {
    if let Err(error) = store.kv_set(&seen_key(id), "1") {
        tracing::warn!(letter = id, error = format!("{error:#}"), "couldn't remember a letter was taken");
    }
}

/// Requests this computer's bots sent to other computers or to a session's mailbox here, by
/// letter id, until their outcome comes back.
#[derive(Clone, Debug)]
struct RemoteEnded {
    id: String,
    status: RequestStatus,
    requester_id: Option<String>,
}

#[derive(Clone, Debug)]
struct InboundRequest {
    network: String,
    requester: Address,
    addressed_bot: String,
    actor_bot: String,
    cancel_requested: bool,
}

#[derive(Clone, Debug)]
struct InboundEnded {
    id: String,
    network: String,
    requester: Address,
    addressed_bot: String,
    status: RequestStatus,
}

enum InboundCancel {
    Stop { actor_bot: String },
    Duplicate,
    AlreadyTerminal(RequestStatus),
    NotInMemory,
}

#[derive(Default)]
pub struct Waiting {
    all: Mutex<HashMap<String, Waiter>>,
    /// The latest requests to sessions here that ended, by `(session key, id)`, and whether their
    /// session answered them: an answer sent again (a retry) is taken as delivered, and one after
    /// the request expired is refused, rather than either becoming a new request.
    /// The bot that asked and the address its letter was signed with, when it was answered.
    ended: Mutex<std::collections::VecDeque<Ended>>,
    /// Settled remote requests by `request_id`, so duplicate terminal receipts or late heartbeats
    /// stay idempotent instead of overwriting terminal state or re-emitting replies.
    remote_ended: Mutex<std::collections::VecDeque<RemoteEnded>>,
    /// Active remote requests received by this host, keyed by `request_id`, for authorized remote cancel.
    inbound: Mutex<HashMap<String, InboundRequest>>,
    /// Recently ended remote requests received by this host, so late cancels after terminal settlement are ignored.
    inbound_ended: Mutex<std::collections::VecDeque<InboundEnded>>,
}

/// A request to a session here that ended: `(session key, id, the names its answer may give if
/// answered)`: the asking bot's id, the address its letter was signed with, and the one the
/// accepted answer named (the bot may be renamed before a retry).
type Ended = (String, String, Option<Vec<String>>);

/// How many ended requests to sessions `Waiting` remembers.
const ANSWERED_KEPT: usize = 256;

struct Waiter {
    to: ReplyTo,
    quote: String,
    /// How the recipient is shown ("Reviewer on desk").
    peer: String,
    /// The coding agent's session on this computer it went to, the only one whose answer ends it,
    /// and the address the letter was signed with (the bot's then), which its answer may name.
    session: Option<(String, String, AgentKind)>,
    /// The chain's hops when it went to that session, which its answer carries back.
    hops: u8,
    /// When it stops waiting (Unix ms): a request to an agent that isn't a Codync bot (a coding
    /// agent's session) may never be answered. `None` for a bot, which always answers.
    until: Option<i64>,
    stage: Option<HeartbeatStage>,
    stage_seq: u64,
    last_heartbeat_ms: Option<i64>,
    requester_id: Option<String>,
    remote_route: Option<(String, String, Address)>,
    cancel_requested: bool,
}

enum TerminalTake {
    Taken(Box<Waiter>),
    AlreadyEnded(RequestStatus),
    NotFound,
}

enum HeartbeatApply {
    Update { entry: Option<String>, peer: String, replies: bool },
    Stale,
    AlreadyEnded,
    NotFound,
}

/// How long a request to an agent that isn't a Codync bot waits for its answer.
pub(crate) const SESSION_WAIT_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Where an answer goes.
enum ReplyTo {
    /// One of this computer's bots, with the request's message in the conversation, and the conversation it asked
    /// from (none: its own chat).
    Bot { id: String, entry: String, origin: Option<String> },
    /// A child relay spawned from an active `BotRequest` turn on this computer.
    Relay { sender: String, entry: String, parent_request_id: String },
    /// A remote member's turn in a group chat on this computer.
    Group {
        member_id: String,
        member_name: String,
        lane: Lane,
        /// Room epoch that dispatched this ask; Stop / watchdog / pause supersedes it.
        epoch: u64,
        /// Per-member generation bumped when `steer()` specifically targets this member.
        member_gen: u64,
        tx: tokio::sync::oneshot::Sender<Result<Option<String>>>,
    },
    /// The asker's replies, by the letter's id: the cloud assistant's, or an agent's on this
    /// computer that isn't a bot (`assistant::Asker`).
    Replies,
}

impl Waiting {
    fn insert(&self, id: String, waiter: Waiter) {
        self.all.locked().insert(id, waiter);
    }

    fn take(&self, id: &str) -> Option<Waiter> {
        self.all.locked().remove(id)
    }

    /// The session `key` answers request `id`, naming a bot `named` (its id) or `to` (as typed):
    /// what the request is, checked and, when it ends here, taken and remembered as answered, all
    /// under one lock, so two copies of an answer (or one during an expiry) can't both miss it.
    /// `alive`: whether the bot that asked is still there to take an answer.
    fn answer(&self, id: &str, key: &str, named: &str, to: &str, alive: impl FnOnce(&str) -> bool) -> Answer {
        let mut all = self.all.locked();
        let Some(w) = all.get(id) else {
            let ended = self.ended.locked();
            return match ended.iter().find(|(k, i, _)| k == key && i == id) {
                None => Answer::Unknown,
                Some((.., None)) => Answer::Ended(false),
                // A retry counts as delivered only to the bot it went to.
                Some((.., Some(usable))) if usable[0] != named && !usable.iter().any(|n| n == to) => {
                    Answer::WrongBot(usable[0].clone())
                }
                Some(_) => Answer::Ended(true),
            };
        };
        let (asker, signed) = match (&w.session, &w.to) {
            (Some((k, signed, _)), ReplyTo::Bot { id, .. }) if k == key => (id, signed),
            (Some(_), _) => return Answer::OtherSession,
            (None, _) => return Answer::Unknown,
        };
        // By the bot's id, its address now, or the one its letter was signed with (it may have
        // been renamed since).
        if named != asker && to != signed {
            return Answer::WrongBot(asker.clone());
        }
        let gone = !alive(asker);
        let answered = (!gone).then(|| vec![asker.clone(), signed.clone(), to.to_owned()]);
        let waiter = all.remove(id).expect("found above, under the same lock");
        self.mark_ended(key, id, answered);
        if gone { Answer::Ended(false) } else { Answer::Ends(Box::new(waiter)) }
    }

    /// The request `id`, taken when it went to the session `key` (`None`: to another computer).
    fn take_for(&self, id: &str, key: Option<&str>) -> Option<Waiter> {
        let mut all = self.all.locked();
        let fits = all.get(id).is_some_and(|w| w.session.as_ref().map(|(k, ..)| k.as_str()) == key);
        fits.then(|| all.remove(id)).flatten()
    }

    /// Drops every pending remote group waiter for `group` (Stop / new user epoch / watchdog trip).
    /// Late letters then find no waiter; in-flight `run` sees a closed oneshot and treats it as a pass.
    pub(crate) fn take_group_waiters(&self, group: &str) -> usize {
        let mut all = self.all.locked();
        let ids: Vec<String> = all
            .iter()
            .filter(|(_, w)| matches!(&w.to, ReplyTo::Group { lane, .. } if lane.chat == group))
            .map(|(id, _)| id.clone())
            .collect();
        let n = ids.len();
        for id in ids {
            all.remove(&id);
        }
        n
    }

    /// Drops pending remote group waiters only for `members` in `group` (used by targeted `steer()`).
    pub(crate) fn take_group_member_waiters(&self, group: &str, members: &[String]) -> usize {
        let mut all = self.all.locked();
        let ids: Vec<String> = all
            .iter()
            .filter(|(_, w)| {
                matches!(
                    &w.to,
                    ReplyTo::Group { lane, member_id, .. }
                        if lane.chat == group && members.iter().any(|m| m == member_id)
                )
            })
            .map(|(id, _)| id.clone())
            .collect();
        let n = ids.len();
        for id in ids {
            all.remove(&id);
        }
        n
    }

    /// Request `id` to the session `key` ended, answered or not. Called with `all` locked.
    fn mark_ended(&self, key: &str, id: &str, answered: Option<Vec<String>>) {
        let mut ended = self.ended.locked();
        ended.push_back((key.to_owned(), id.to_owned(), answered));
        if ended.len() > ANSWERED_KEPT {
            ended.pop_front();
        }
    }

    /// Request `id` stops waiting at `until`.
    fn wait_until(&self, id: &str, until: Option<i64>) {
        if let Some(w) = self.all.locked().get_mut(id) {
            w.until = until;
        }
    }

    /// Atomically settles and removes a remote (`session: None`) waiter on terminal receipt, or
    /// reports that `id` has already settled so duplicate terminal receipts stay idempotent.
    fn take_remote_terminal(&self, id: &str, status: RequestStatus) -> TerminalTake {
        let mut all = self.all.locked();
        if let Some(prev) = self.remote_ended.locked().iter().find(|e| e.id == id) {
            return TerminalTake::AlreadyEnded(prev.status);
        }
        let fits = all.get(id).is_some_and(|w| w.session.is_none());
        if !fits {
            return TerminalTake::NotFound;
        }
        let Some(waiter) = all.remove(id) else {
            return TerminalTake::NotFound;
        };
        self.record_remote_ended(id, status, waiter.requester_owner().map(str::to_owned));
        TerminalTake::Taken(Box::new(waiter))
    }

    /// Applies a non-terminal stage heartbeat to an open remote waiter without popping it, keeping
    /// stage progression monotonic and ignoring heartbeats after terminal settlement.
    fn heartbeat_remote(&self, id: &str, hb: &StageHeartbeat) -> HeartbeatApply {
        let mut all = self.all.locked();
        if self.remote_ended.locked().iter().any(|e| e.id == id) {
            return HeartbeatApply::AlreadyEnded;
        }
        let Some(w) = all.get_mut(id) else {
            return HeartbeatApply::NotFound;
        };
        if w.session.is_some() {
            return HeartbeatApply::NotFound;
        }
        if let (Some(cur), Some(next)) = (w.stage, hb.stage)
            && next < cur
        {
            return HeartbeatApply::Stale;
        }
        let stage_advances = match (w.stage, hb.stage) {
            (None, Some(_)) => true,
            (Some(cur), Some(next)) => next > cur,
            _ => false,
        };
        let seq_advances = hb.seq > 0 && hb.seq > w.stage_seq;
        let first_unknown = w.last_heartbeat_ms.is_none() && hb.stage.is_none();
        if !stage_advances && !seq_advances && !first_unknown {
            return HeartbeatApply::Stale;
        }
        if stage_advances {
            w.stage = hb.stage;
        }
        if hb.seq > w.stage_seq {
            w.stage_seq = hb.seq;
        }
        w.last_heartbeat_ms = Some(hb.at_ms.unwrap_or_else(now_ms));
        let (entry, replies) = match &w.to {
            ReplyTo::Bot { entry, .. } | ReplyTo::Relay { entry, .. } => (Some(entry.clone()), false),
            ReplyTo::Replies => (None, true),
            ReplyTo::Group { .. } => (None, false),
        };
        HeartbeatApply::Update { entry, peer: w.peer.clone(), replies }
    }

    /// Request `id` to another computer ended. Called with `all` locked.
    fn record_remote_ended(&self, id: &str, status: RequestStatus, requester_id: Option<String>) {
        let mut remote_ended = self.remote_ended.locked();
        if remote_ended.iter().any(|e| e.id == id) {
            return;
        }
        remote_ended.push_back(RemoteEnded { id: id.to_owned(), status, requester_id });
        if remote_ended.len() > REMOTE_ENDED_KEPT {
            remote_ended.pop_front();
        }
    }

    fn register_inbound(&self, id: &str, network: &str, requester: &Address, addressed_bot: &str, actor_bot: &str) {
        self.inbound.locked().insert(
            id.to_owned(),
            InboundRequest {
                network: network.to_owned(),
                requester: requester.clone(),
                addressed_bot: addressed_bot.to_owned(),
                actor_bot: actor_bot.to_owned(),
                cancel_requested: false,
            },
        );
    }

    fn remove_inbound(&self, id: &str) {
        self.inbound.locked().remove(id);
    }

    fn mark_inbound_ended(&self, id: &str, status: RequestStatus) {
        let Some(entry) = self.inbound.locked().remove(id) else {
            return;
        };
        let mut ended = self.inbound_ended.locked();
        if ended.iter().any(|e| e.id == id) {
            return;
        }
        ended.push_back(InboundEnded {
            id: id.to_owned(),
            network: entry.network,
            requester: entry.requester,
            addressed_bot: entry.addressed_bot,
            status,
        });
        if ended.len() > REMOTE_ENDED_KEPT {
            ended.pop_front();
        }
    }

    fn claim_inbound_cancel(
        &self,
        network: &str,
        from: &Address,
        addressed_bot: Option<&str>,
        id: &str,
    ) -> Result<InboundCancel> {
        let mut inbound = self.inbound.locked();
        if let Some(entry) = inbound.get_mut(id) {
            anyhow::ensure!(
                entry.network == network
                    && *from == entry.requester
                    && addressed_bot == Some(entry.addressed_bot.as_str()),
                "unauthorized cancel for request {id}"
            );
            if entry.cancel_requested {
                return Ok(InboundCancel::Duplicate);
            }
            entry.cancel_requested = true;
            return Ok(InboundCancel::Stop { actor_bot: entry.actor_bot.clone() });
        }
        let ended = self.inbound_ended.locked();
        if let Some(entry) = ended.iter().find(|e| e.id == id) {
            anyhow::ensure!(
                entry.network == network
                    && *from == entry.requester
                    && addressed_bot == Some(entry.addressed_bot.as_str()),
                "unauthorized cancel for request {id}"
            );
            return Ok(InboundCancel::AlreadyTerminal(entry.status));
        }
        Ok(InboundCancel::NotInMemory)
    }

    /// The requests whose wait is over, taken.
    fn expired(&self, now: i64) -> Vec<(String, Waiter)> {
        let mut all = self.all.locked();
        let over: Vec<String> =
            all.iter().filter(|(_, w)| w.until.is_some_and(|until| until <= now)).map(|(id, _)| id.clone()).collect();
        let taken: Vec<(String, Waiter)> = over.into_iter().filter_map(|id| all.remove(&id).map(|w| (id, w))).collect();
        for (id, w) in &taken {
            if let Some((key, ..)) = &w.session {
                self.mark_ended(key, id, None);
            } else {
                self.record_remote_ended(id, RequestStatus::Failed, w.requester_owner().map(str::to_owned));
            }
        }
        taken
    }
}

impl Waiter {
    fn requester_owner(&self) -> Option<&str> {
        self.requester_id.as_deref().or(match &self.to {
            ReplyTo::Bot { id, .. } | ReplyTo::Relay { sender: id, .. } => Some(id.as_str()),
            ReplyTo::Group { .. } | ReplyTo::Replies => None,
        })
    }
}

pub(super) fn mark_inbound_ended(hub: &Hub, id: &str, status: RequestStatus) {
    hub.waiting.mark_inbound_ended(id, status);
}

/// What an answer from a session here is to (`Waiting::answer`).
enum Answer {
    /// The request it ends, now taken.
    Ends(Box<Waiter>),
    /// A request to it that ended lately: answered (a retry), or not (it expired).
    Ended(bool),
    /// A request to another session.
    OtherSession,
    /// Its own request, but the bot it names (a mix-up) isn't the one that asked, which is this.
    WrongBot(String),
    Unknown,
}

/// Ends requests whose wait ran out, every hour, so one to a session that never answers doesn't
/// wait on in the asker's chat until the next request comes.
pub(crate) async fn expire_loop(hub: Arc<Hub>) {
    let mut timer = tokio::time::interval(Duration::from_hours(1));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        expire(&hub);
    }
}

/// Ends the requests that waited their full time for an agent that never answered, as failed.
fn expire(hub: &Hub) {
    for (id, waiter) in hub.waiting.expired(now_ms()) {
        let why = "No answer within a week: it never read or answered this.";
        if let Some((_, _, kind)) = &waiter.session {
            crate::analytics::network_session(hub, crate::analytics::SessionAction::Expired, *kind);
        }
        let hops = waiter.hops;
        replied(hub, &id, waiter, why, Some(RequestStatus::Failed), hops, codync_network::Access::Allow);
    }
}

/// When a request to `to` stops waiting: never for a Codync bot.
fn wait_until(hub: &Hub, to: &Target) -> Option<i64> {
    (!offers_bot(hub, to)).then(|| now_ms() + SESSION_WAIT_MS)
}

/// Where the outcome of a request from another computer goes.
#[derive(Clone)]
pub(crate) struct Return {
    /// The network the request came through (`network::Slot::id`).
    network: String,
    to: Address,
    request: String,
    /// The answering bot's address name when the request came.
    from: String,
    /// Whether the sender opted into lightweight ACK / stage heartbeats.
    ack: bool,
}

/// The letters that reach this computer's bots.
pub async fn listen(hub: Arc<Hub>, network: String, mut inbox: mpsc::Receiver<Message>) {
    while let Some(m) = inbox.recv().await {
        if let Err(error) = take(&hub, &network, &m) {
            tracing::warn!(error = format!("{error:#}"), "couldn't take a letter from another computer");
            crate::analytics::network_failed(&hub, NetworkStage::Receive);
        }
    }
}

fn take(hub: &Arc<Hub>, network: &str, m: &Message) -> Result<()> {
    if super::delegation::is_endpoint(&m.to) {
        if already_seen(&hub.store, &m.id) {
            return Ok(());
        }
        super::delegation::take(hub, network, m)?;
        mark_seen(&hub.store, &m.id);
        return Ok(());
    }
    if already_seen(&hub.store, &m.id) {
        tracing::debug!(letter = %m.id, "dropping a letter this computer already took");
        return Ok(());
    }
    let parsed_meta = parse_codync_meta(m.meta.as_ref());
    if let CodyncMeta::Cancel { request_id } = parsed_meta {
        let target_id = match (m.reply_to.as_deref(), request_id.as_deref()) {
            (Some(rt), Some(mid)) => {
                anyhow::ensure!(rt == mid, "mismatched cancel requestId");
                rt
            }
            (Some(rt), None) => rt,
            (None, Some(mid)) => mid,
            (None, None) => anyhow::bail!("cancel letter is missing requestId"),
        };
        take_cancel(hub, network, m, target_id)?;
        mark_seen(&hub.store, &m.id);
        return Ok(());
    }
    if let Some(reply_to) = m.reply_to.as_deref() {
        match parsed_meta {
            CodyncMeta::Cancel { .. } => unreachable!("handled above"),
            CodyncMeta::Heartbeat(hb) => {
                if let HeartbeatApply::Update { entry, peer, replies } = hub.waiting.heartbeat_remote(reply_to, &hb) {
                    if replies && hb.stage == Some(HeartbeatStage::Running) {
                        hub.assistant.started(reply_to);
                    }
                    if let Some(entry_id) = entry {
                        if super::conversation::record(hub, &entry_id).is_some() {
                            super::conversation::apply_heartbeat(hub, &entry_id, &peer, &hb);
                        } else {
                            apply_heartbeat_entry(hub, &entry_id, &peer, &hb);
                        }
                    }
                    let next_outcome = match hb.stage {
                        Some(HeartbeatStage::Received | HeartbeatStage::Queued) => RequestStatus::Queued,
                        Some(HeartbeatStage::Running) | None => RequestStatus::Sent,
                    };
                    update_request(&hub.store, reply_to, next_outcome, OutboxStatus::Sent);
                }
                mark_seen(&hub.store, &m.id);
                return Ok(());
            }
            CodyncMeta::Terminal(status) => match hub.waiting.take_remote_terminal(reply_to, status) {
                TerminalTake::Taken(waiter) => {
                    let from =
                        hub.network.address_text(&Target { network: network.to_owned(), address: m.from.clone() });
                    hold_answer(hub, &waiter, &from, m.access)?;
                    replied(hub, reply_to, *waiter, &m.body, Some(status), m.hops, m.access);
                    mark_seen(&hub.store, &m.id);
                    return Ok(());
                }
                TerminalTake::AlreadyEnded(existing) => {
                    tracing::debug!(
                        request = reply_to,
                        existing = ?existing,
                        letter = %m.id,
                        "ignoring duplicate terminal receipt"
                    );
                    mark_seen(&hub.store, &m.id);
                    return Ok(());
                }
                TerminalTake::NotFound if is_request_terminal(&hub.store, reply_to) => {
                    tracing::debug!(request = reply_to, letter = %m.id, "ignoring terminal receipt already settled in ledger");
                    mark_seen(&hub.store, &m.id);
                    return Ok(());
                }
                TerminalTake::NotFound => {}
            },
            CodyncMeta::LegacyReply => match hub.waiting.take_remote_terminal(reply_to, RequestStatus::Completed) {
                TerminalTake::Taken(waiter) => {
                    let from =
                        hub.network.address_text(&Target { network: network.to_owned(), address: m.from.clone() });
                    hold_answer(hub, &waiter, &from, m.access)?;
                    replied(hub, reply_to, *waiter, &m.body, None, m.hops, m.access);
                    mark_seen(&hub.store, &m.id);
                    return Ok(());
                }
                TerminalTake::AlreadyEnded(existing) => {
                    tracing::debug!(
                        request = reply_to,
                        existing = ?existing,
                        letter = %m.id,
                        "ignoring duplicate legacy reply"
                    );
                    mark_seen(&hub.store, &m.id);
                    return Ok(());
                }
                TerminalTake::NotFound if is_request_terminal(&hub.store, reply_to) => {
                    tracing::debug!(request = reply_to, letter = %m.id, "ignoring legacy reply already settled in ledger");
                    mark_seen(&hub.store, &m.id);
                    return Ok(());
                }
                TerminalTake::NotFound => {}
            },
        }
    }
    let back = Return {
        network: network.to_owned(),
        to: m.from.clone(),
        request: m.id.clone(),
        from: m.to.clone(),
        ack: supports_ack(m.meta.as_ref()),
    };
    if let Some(session) = hub.network.sessions.by_address(&hub.store, &m.to) {
        return to_session(hub, &session, m, &back);
    }
    let target = hub.network.bot_for(&m.to).ok_or_else(|| anyhow!("no bot called {} here", m.to));
    let group_meta = m.meta.as_ref().and_then(|meta| meta.get(crate::chat::group::GROUP_META_KEY));
    let target = target.and_then(|bot| visible_bot(hub, &bot)).and_then(|bot| {
        // A cloud assistant asking through another computer: this one's rows for it decide too, and the stricter of
        // those and the sending computer's row holds the bot's work.
        if m.from.agent == super::assistant::HANDLE && m.reply_to.is_none() {
            let cloud = super::assistant::letter_access(hub, cloud_client(m), &[&m.to], Some(&bot))?;
            return Ok((bot, crate::access::stricter(m.access, cloud)));
        }
        Ok((bot, m.access))
    });
    match target {
        Ok((target, access)) if group_meta.is_some() => {
            let Some(raw_meta) = group_meta else {
                unreachable!("checked is_some above");
            };
            let err_back = Return {
                network: network.to_owned(),
                to: m.from.clone(),
                request: m.id.clone(),
                from: m.to.clone(),
                ack: false,
            };
            match take_group(hub, network, &target, access, m, raw_meta, back) {
                Ok(()) => {
                    mark_seen(&hub.store, &m.id);
                    Ok(())
                }
                Err(error) if m.wake && m.reply_to.is_none() => {
                    send_back(hub, &err_back, format!("Couldn't take it: {error:#}"), RequestStatus::Failed, m.hops);
                    mark_seen(&hub.store, &m.id);
                    Err(error)
                }
                Err(error) => Err(error),
            }
        }
        // A note, or a reply this computer no longer waits for (it restarted): the chat shows it.
        Ok((target, _)) if !m.wake || m.reply_to.is_some() => {
            note(hub, network, &target, m);
            mark_seen(&hub.store, &m.id);
            Ok(())
        }
        Ok((target, access)) => {
            requested(hub, network, &target, m, access, back)?;
            mark_seen(&hub.store, &m.id);
            Ok(())
        }
        // The bot went away after this computer took the request, or it doesn't take the sender's
        // requests: the sender would wait for good.
        Err(error) if m.wake && m.reply_to.is_none() => {
            send_back(hub, &back, format!("Couldn't take it: {error:#}"), RequestStatus::Failed, m.hops);
            mark_seen(&hub.store, &m.id);
            Err(error)
        }
        Err(error) => Err(error),
    }
}

/// A letter for a coding agent's session here goes to its mailbox, under its own id: the session
/// answers it (`replyTo`) with a letter of its own, which reaches the sender's waiting request.
fn to_session(hub: &Arc<Hub>, session: &Session, m: &Message, back: &Return) -> Result<()> {
    let request = m.wake && m.reply_to.is_none();
    if m.meta.as_ref().and_then(|meta| meta.get(crate::chat::group::GROUP_META_KEY)).is_some() {
        let error = anyhow!("coding agent sessions cannot host remote group turns");
        if request {
            send_back(hub, back, format!("Couldn't take it: {error:#}"), RequestStatus::Failed, m.hops);
        }
        return Err(error);
    }
    // A cloud assistant writing through another computer: this one's rows for it decide too.
    // Any `replyTo` here matched none of this computer's requests (`take` ends those first), so
    // it gets no pass.
    if m.from.agent == super::assistant::HANDLE
        && let Err(error) = super::assistant::letter_access(hub, cloud_client(m), &[&session.address], None)
    {
        if request {
            send_back(hub, back, format!("Couldn't take it: {error:#}"), RequestStatus::Failed, m.hops);
        }
        return Err(error);
    }
    // Named with its network while this computer is in several, so the session can answer it.
    let from = hub.network.address_text(&Target { network: back.network.clone(), address: m.from.clone() });
    super::mailbox::post(hub, session, Mail::new(Some(&m.id), &from, &m.body, m.reply_to.as_deref()))?;
    Ok(())
}

/// A session here answers letter `reply_to` from another computer: the answer that says how it
/// ended (`meta`), which that computer takes since it asked, into the asker's chat or mailbox.
pub(super) fn session_answer(
    hub: &Arc<Hub>,
    from: &str,
    to: &Target,
    reply_to: &str,
    body: &str,
) -> impl Future<Output = Result<Sent>> + Send + 'static {
    let ready = hub.network.slot(Some(&to.network)).and_then(|slot| hub.network.send_as(from).map(|()| slot.node));
    let letter = Letter::new(from, to.address.clone(), body)
        .reply_to(reply_to.to_owned())
        .meta(json!({"codync": RequestStatus::Completed}));
    let hub = hub.clone();
    async move { ready?.send(letter).await.inspect_err(|_| crate::analytics::network_failed(&hub, NetworkStage::Reply)) }
}

/// How a bot on another computer is shown: its name and computer, from that network's directory.
fn peer_name(hub: &Hub, network: &str, address: &Address) -> String {
    if address.agent == super::assistant::HANDLE {
        return format!("{} on {}", super::assistant::NAME, address.computer);
    }
    let name = hub.network.slot(Some(network)).ok().and_then(|slot| {
        slot.node
            .directory()
            .into_iter()
            .find(|p| p.name == address.computer)
            .and_then(|p| p.agents.into_iter().find(|a| a.id == address.agent))
            .map(|a| a.name)
    });
    name.map_or_else(|| address.to_string(), |name| format!("{name} on {}", address.computer))
}

/// One of this computer's bots asks a bot on another computer.
#[cfg(test)]
pub(super) async fn message(
    hub: &Arc<Hub>,
    source: &BotConfig,
    turn: &str,
    to: &Target,
    message: &str,
) -> Result<Value> {
    message_with_relay(hub, source, turn, to, message, None).await
}

fn align_outbound_relay(
    hub: &Hub,
    source_id: &str,
    sender_addr: &str,
    mut relay: super::relay::RelayContext,
) -> super::relay::RelayContext {
    let sender_aliases = super::local_bot_aliases(hub, source_id);
    let sender_norm = super::relay::normalize_bot_id(sender_addr);
    if !sender_norm.is_empty() && !relay.call_chain.is_empty() {
        let prev_len = relay.call_chain.len() - 1;
        let last_is_self = sender_aliases.iter().any(|alias| alias == &relay.call_chain[prev_len]);
        let norm_in_prev = relay.call_chain[..prev_len].iter().any(|entry| entry == &sender_norm);
        if last_is_self && !norm_in_prev {
            relay.call_chain[prev_len] = sender_norm;
        }
    }
    relay
}

fn cancel_unsent_request(hub: &Hub, id: &str, entry: &str) {
    update_request(&hub.store, id, RequestStatus::Cancelled, OutboxStatus::Dead);
    if matches!(hub.waiting.take_remote_terminal(id, RequestStatus::Cancelled), TerminalTake::NotFound) {
        hub.waiting.take(id);
    }
    let _ = hub.store.kv_delete(&waiting_remote_key(id));
    super::conversation::finish(hub, entry, &End::Cancelled("Cancelled before execution."), false);
}

pub(super) async fn message_with_relay(
    hub: &Arc<Hub>,
    source: &BotConfig,
    turn: &str,
    to: &Target,
    message: &str,
    max_relay_depth: Option<u8>,
) -> Result<Value> {
    check_request(hub, turn, message)?;
    let node = hub.network.slot(Some(&to.network))?.node;
    let from = hub.network.handle_of(&source.id).ok_or_else(|| anyhow!("this bot isn't on the network"))?;
    let sender_addr = node.name().map_or_else(|| from.clone(), |comp| format!("{from}@{comp}"));
    let target_addr = to.address.to_string();
    // Chains on this computer have no hop limit, but between computers the network keeps one: refused here, before
    // a request is opened that sending would fail.
    let max_hops = hub.team.max_hops();
    if hub.team.answering(turn) {
        let Some((parent_id, parent_relay)) = hub.team.active_relay(turn) else {
            let _ = super::reserve(hub, source, turn, None)?;
            bail!("message_bot isn't available while answering another bot's request");
        };
        if parent_relay.contains_bot(&target_addr) {
            bail!(
                "relay cycle detected: {target_addr} is already in call chain [{}]",
                parent_relay.call_chain.join(" -> ")
            );
        }
        let aligned_parent = align_outbound_relay(hub, &source.id, &sender_addr, parent_relay);
        let next_relay = aligned_parent.advance_for_request(
            &parent_id,
            &target_addr,
            codync_network::Access::Allow,
            max_hops,
            max_relay_depth,
        )?;
        if super::limit::hops(hub, turn) >= max_hops {
            bail!(
                "this chain already had {max_hops} handoffs, the most one can have between computers: tell your user where things stand and end your turn"
            );
        }
        if crate::chat::work::request_wait::active_for_actor(hub, turn).is_none_or(|(id, ..)| id != parent_id) {
            bail!("parent bot request already ended or was cancelled");
        }
        let hops = super::reserve(hub, source, turn, None)?;
        let letter = Letter::new(from, to.address.clone(), message)
            .hops(hops)
            .meta(json!({"codync": {"ack": 1, "relay": &next_relay}}));
        let result = send_with_relay(
            hub,
            &node,
            source,
            to,
            letter,
            Some(&next_relay),
            Some((turn, &parent_id)),
            Asking { turn, origin: None, asker: None },
        )
        .await;
        hub.team.release_message(&source.id);
        return result;
    }

    if super::limit::hops(hub, turn) >= max_hops {
        bail!(
            "this chain already had {max_hops} handoffs, the most one can have between computers: tell your user where things stand and end your turn"
        );
    }
    let origin = super::conversation::at(hub, turn).map(|c| c.id);
    let requested_depth = max_relay_depth.unwrap_or(0);
    if requested_depth > super::relay::MAX_RELAY_DEPTH {
        bail!("maxRelayDepth {requested_depth} exceeds hard limit {}", super::relay::MAX_RELAY_DEPTH);
    }
    let mut letter = Letter::new(from, to.address.clone(), message);
    let root_relay = if requested_depth > 0 {
        Some(super::relay::RelayContext::root(
            &letter.id,
            &sender_addr,
            &target_addr,
            requested_depth,
            codync_network::Access::Allow,
            max_hops,
        )?)
    } else {
        None
    };
    letter.meta = Some(match &root_relay {
        Some(ctx) => json!({"codync": {"ack": 1, "relay": ctx}}),
        None => json!({"codync": {"ack": 1}}),
    });
    // ponytail: the slot covers sending only; the other computer bounds the work it takes on.
    let hops = super::reserve(hub, source, turn, None)?;
    letter = letter.hops(hops);
    let asker = crate::chat::work::thread_reply::asking(hub, turn);
    let result =
        send_with_relay(hub, &node, source, to, letter, root_relay.as_ref(), None, Asking { turn, origin, asker })
            .await;
    hub.team.release_message(&source.id);
    result
}

fn track_outbound_relay(
    hub: &Hub,
    source_id: &str,
    id: &str,
    entry: &str,
    peer: &str,
    relay_turn: Option<(&str, &str)>,
) -> Result<()> {
    if let Some((turn, parent_id)) = relay_turn {
        if !crate::chat::work::request_wait::record_child_relay_for_request(hub, turn, parent_id, id, peer) {
            cancel_unsent_request(hub, id, entry);
            bail!("parent bot request already ended or was cancelled");
        }
        hub.team.relay_tracker().register_request(
            id,
            source_id,
            super::relay::TrackedTarget::Remote { sender_bot_id: source_id.to_owned() },
            Some(parent_id),
        );
        let parent_gone = crate::chat::work::request_wait::active_for_actor(hub, turn)
            .is_none_or(|(active_id, ..)| active_id != parent_id);
        let cancel_requested = hub.waiting.all.locked().get(id).is_none_or(|w| w.cancel_requested);
        if parent_gone || cancel_requested {
            crate::chat::work::request_wait::rollback_child_relay(hub, turn, parent_id, id);
            hub.team.relay_tracker().unregister_request(id);
            cancel_unsent_request(hub, id, entry);
            bail!("parent bot request already ended or was cancelled");
        }
    } else {
        hub.team.relay_tracker().register_request(
            id,
            source_id,
            super::relay::TrackedTarget::Remote { sender_bot_id: source_id.to_owned() },
            None,
        );
    }
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "relay routing, parent turn and origin travel with outbound send")]
async fn send_with_relay(
    hub: &Arc<Hub>,
    node: &Node,
    source: &BotConfig,
    to: &Target,
    letter: Letter,
    relay: Option<&super::relay::RelayContext>,
    relay_turn: Option<(&str, &str)>,
    asking: Asking<'_>,
) -> Result<Value> {
    let Asking { turn, origin, asker } = asking;
    // A thread waits only for a Codync bot, which always answers; an agent's session may never.
    let waits = asker.is_some() && offers_bot(hub, to);
    let (id, address, computer) = (letter.id.clone(), hub.network.address_text(to), letter.to.computer.clone());
    let peer = peer_name(hub, &to.network, &letter.to);
    let relay_parent = relay_turn.map(|(_, parent_id)| parent_id);
    expire(hub);
    record_request_for(&hub.store, &to.network, &letter, Some(&source.id), relay)?;
    let route = Some((to.network.clone(), letter.from.clone(), letter.to.clone()));
    let asked = Asked { source, id: &id, address: &address, peer: &peer, body: &letter.body, origin, asker };
    let entry = match open_request_in_conversation(hub, asked, None, route, relay, relay_parent, letter.hops) {
        Ok(opened) => opened,
        Err(error) => {
            update_request(&hub.store, &id, RequestStatus::Failed, OutboxStatus::Dead);
            return Err(error);
        }
    };
    hub.waiting.wait_until(&id, wait_until(hub, to));
    if relay_parent.is_none() && hub.store.kv_get("outbox.disabled").as_deref() != Some("1") {
        let saved = RemoteWaiter {
            sender_bot_id: source.id.clone(),
            entry_id: entry.clone(),
            peer: peer.clone(),
            quote: truncate(&letter.body, REQUEST_QUOTE_BYTES),
            hops: letter.hops,
            created_at: now_ms(),
            until: wait_until(hub, to),
        };
        let _ = save_remote_waiter(&hub.store, &id, &saved).inspect_err(|error| {
            tracing::warn!(request = %id, error = format!("{error:#}"), "couldn't persist a remote waiter");
        });
    }
    track_outbound_relay(hub, &source.id, &id, &entry, &peer, relay_turn)?;
    // Before it goes out: an answer can come before the send returns.
    if waits {
        crate::chat::work::thread_reply::sent(hub, turn, &id);
    }
    let said = match node.send(letter).await {
        Ok(Sent::Delivered) => {
            update_request(&hub.store, &id, RequestStatus::Sent, OutboxStatus::Sent);
            super::conversation::started(hub, &entry);
            format!("Queued on {computer}.")
        }
        Ok(Sent::Queued) => {
            update_request(&hub.store, &id, RequestStatus::Queued, OutboxStatus::Pending);
            format!("{computer} is away; it gets this when it's back (within a day).")
        }
        Err(error) => {
            if let Some((turn, parent_id)) = relay_turn {
                crate::chat::work::request_wait::rollback_child_relay(hub, turn, parent_id, &id);
            }
            hub.team.relay_tracker().unregister_request(&id);
            update_request(&hub.store, &id, RequestStatus::Failed, OutboxStatus::Dead);
            crate::analytics::network_failed(hub, NetworkStage::Send);
            crate::chat::work::thread_reply::closed(hub, turn, &id);
            return Err(fail_request(hub, &id, &entry, error));
        }
    };
    if let Some((turn, parent_id)) = relay_turn
        && crate::chat::work::request_wait::active_for_actor(hub, turn)
            .is_none_or(|(active_id, ..)| active_id != parent_id)
    {
        crate::chat::work::request_wait::rollback_child_relay(hub, turn, parent_id, &id);
        let _ = cancel_request(hub, CancelCaller::Bot(&source.id), Some(&source.id), &id).await;
        bail!("parent bot request already ended or was cancelled");
    }
    let note = if relay_parent.is_some() {
        format!(
            "{said} Relayed. The reply will be awaited and aggregated automatically before your request reply returns."
        )
    } else {
        format!("{said} The reply comes back to you as a new turn where you asked: don't wait or poll for it.")
    };
    Ok(json!({
        "requestId": id, "botId": address, "name": peer, "status": RequestStatus::Queued,
        "note": note,
    }))
}

/// Where a request to another computer was asked from: the running turn, the conversation, the thread.
struct Asking<'a> {
    turn: &'a str,
    origin: Option<String>,
    asker: Option<Asker>,
}

/// A request one of this computer's bots sends to an agent that isn't one of them.
struct Asked<'a> {
    source: &'a BotConfig,
    id: &'a str,
    address: &'a str,
    /// How the recipient is shown.
    peer: &'a str,
    body: &'a str,
    /// The conversation it asked from.
    origin: Option<String>,
    /// The thread that asked, where the answer goes (`work::thread_reply`).
    asker: Option<Asker>,
}

/// Opens `asked`: its message in the bot's conversation with that agent, and the waiter its answer ends.
#[cfg_attr(not(test), expect(dead_code, reason = "test helper wrapping open_request_in_conversation"))]
fn open_request(hub: &Hub, asked: Asked<'_>, session: Option<(&Session, String)>, hops: u8) -> Result<String> {
    open_request_in_conversation(hub, asked, session.map(|(s, signed)| (s, hops, signed)), None, None, None, hops)
}

fn open_request_in_conversation(
    hub: &Hub,
    asked: Asked<'_>,
    session: Option<(&Session, u8, String)>,
    remote_route: Option<(String, String, Address)>,
    relay: Option<&super::relay::RelayContext>,
    relay_parent: Option<&str>,
    hops: u8,
) -> Result<String> {
    let Asked { source, id, address, peer, body, origin, asker } = asked;
    let other = Side::Peer { id: address, name: peer };
    let conversation = super::conversation::between(hub, source, other)?;
    let new = super::conversation::New {
        id,
        from: Side::Bot(source),
        to: other,
        text: body,
        hops,
        level: codync_network::Access::Allow,
        origin: origin.as_deref(),
        asker: asker.as_ref(),
        relay,
        relay_parent,
    };
    let entry = super::conversation::open(hub, &conversation.id, &new)?;
    let to = match relay_parent {
        Some(parent_id) => {
            ReplyTo::Relay { sender: source.id.clone(), entry: entry.clone(), parent_request_id: parent_id.to_owned() }
        }
        None => ReplyTo::Bot { id: source.id.clone(), entry: entry.clone(), origin },
    };
    let (session_field, session_hops) =
        session.map_or((None, 0), |(to, s_hops, signed)| (Some((to.key.clone(), signed, to.kind)), s_hops));
    // A session may never answer: its request stops waiting after a while.
    let until = session_field.is_some().then(|| now_ms() + SESSION_WAIT_MS);
    let waiter = Waiter {
        to,
        quote: truncate(body, REQUEST_QUOTE_BYTES),
        peer: peer.to_owned(),
        session: session_field,
        hops: session_hops,
        until,
        stage: None,
        stage_seq: 0,
        last_heartbeat_ms: None,
        requester_id: Some(source.id.clone()),
        remote_route,
        cancel_requested: false,
    };
    hub.waiting.insert(id.to_owned(), waiter);
    Ok(entry)
}

/// Request `id` couldn't go: it waits no more and ends failed.
fn fail_request(hub: &Hub, id: &str, entry: &str, error: anyhow::Error) -> anyhow::Error {
    if matches!(hub.waiting.take_remote_terminal(id, RequestStatus::Failed), TerminalTake::NotFound) {
        hub.waiting.take(id);
    }
    let _ = hub.store.kv_delete(&waiting_remote_key(id));
    super::conversation::finish(hub, entry, &End::Failed(&format!("{error:#}")), false);
    error
}

/// Cancels the requests in `conversation` that wait on another computer or a session here: their askers hear so,
/// and an answer that comes later finds nothing to end.
pub(super) fn cancel_in(hub: &Hub, conversation: &str) {
    let gone: Vec<(String, Waiter)> = {
        let mut all = hub.waiting.all.locked();
        let ids: Vec<String> = all
            .iter()
            .filter(|(_, w)| {
                matches!(&w.to, ReplyTo::Bot { entry, .. }
                    if hub.store.entry(entry).is_some_and(|e| e.bot_id == conversation))
            })
            .map(|(id, _)| id.clone())
            .collect();
        ids.into_iter().filter_map(|id| all.remove(&id).map(|w| (id, w))).collect()
    };
    for (id, waiter) in gone {
        if let Some((key, ..)) = &waiter.session {
            hub.waiting.mark_ended(key, &id, None);
        }
        let hops = waiter.hops;
        replied(hub, &id, waiter, "", Some(RequestStatus::Cancelled), hops, codync_network::Access::Allow);
    }
}

/// Whether a request `bot` sent from `conversation` to an agent that isn't a bot here is still waiting.
pub(super) fn sent_from(hub: &Hub, bot: &str, conversation: &str) -> bool {
    hub.waiting.all.locked().values().any(
        |w| matches!(&w.to, ReplyTo::Bot { id, origin, .. } if id == bot && origin.as_deref() == Some(conversation)),
    )
}

/// One of this computer's bots asks a coding agent's session here: the letter waits in its mailbox,
/// and the session's answer (`replyTo` = the request's id) comes back as the bot's reply turn.
pub(super) fn to_local_session(
    hub: &Arc<Hub>,
    source: &BotConfig,
    turn: &str,
    to: &Session,
    message: &str,
) -> Result<Value> {
    // Keep the session/mailbox route behind the same admission guard as bot and remote requests.
    check_request(hub, turn, message)?;
    let origin = super::conversation::at(hub, turn).map(|c| c.id);
    // Checked like any request (turn, usage brake); the slot goes back at once, since a session may never answer.
    let hops = super::reserve(hub, source, turn, None)?;
    hub.team.release_message(&source.id);
    let id = uuid::Uuid::new_v4().to_string();
    // ponytail: kept in memory like a request to another computer; a host restart forgets it, and
    // the session's answer then reaches the bot as a new request.
    // Signed with the bot's id, which no rename or restart changes, so an answer always finds it.
    let from = source.id.clone();
    let session = Some((to, hops, from));
    // Either failure is the store refusing a write: one category, `ask_failed`.
    let failed = || crate::analytics::network_session(hub, crate::analytics::SessionAction::AskFailed, to.kind);
    // A session may never answer, so a thread doesn't wait for it; an answer that comes still goes to it.
    let asker = crate::chat::work::thread_reply::asking(hub, turn);
    let asked = Asked { source, id: &id, address: &to.address, peer: &to.address, body: message, origin, asker };
    let entry = open_request_in_conversation(hub, asked, session, None, None, None, hops).inspect_err(|_| failed())?;
    if let Err(error) = super::mailbox::post(hub, to, Mail::new(Some(&id), &source.id, message, None)) {
        failed();
        return Err(fail_request(hub, &id, &entry, error));
    }
    crate::analytics::network_session(hub, crate::analytics::SessionAction::Asked, to.kind);
    super::conversation::started(hub, &entry);
    Ok(json!({
        "requestId": id, "botId": to.address, "status": RequestStatus::Queued,
        "note": "Left in that coding agent's inbox: it reads its mail itself, so an answer may take a while or not come. If it answers, the reply comes back to you as a new turn where you asked: don't wait or poll for it.",
    }))
}

/// A session here answers `reply_to`: when that is a bot's request to it, the bot gets the answer
/// as its reply turn. False when it isn't one.
pub(super) fn session_replied(hub: &Hub, session: &Session, reply_to: &str, to: &str, body: &str) -> Result<bool> {
    // A botId naming another bot is a mix-up to correct.
    let named = match hub.network.recipient(to) {
        Ok(crate::network::Recipient::Here(bot)) => bot,
        _ => to.to_owned(),
    };
    // Still there, hidden or not: a hidden bot still runs and takes its replies.
    let alive = |bot: &str| hub.store.bot(bot).ok().flatten().is_some();
    let waiter = match hub.waiting.answer(reply_to, &session.key, &named, to, alive) {
        Answer::Ends(waiter) => *waiter,
        // Sent again after it went through (a retry): delivered already, not a new request.
        Answer::Ended(true) => return Ok(true),
        Answer::Ended(false) => anyhow::bail!(
            "request {reply_to} is closed (it waited a week unanswered, or the bot that asked is gone): your answer wasn't delivered"
        ),
        Answer::OtherSession => {
            anyhow::bail!("letter {reply_to} went to another session: only that session can answer it")
        }
        Answer::WrongBot(asker) => {
            let handle = hub.network.handle_of(&asker).unwrap_or(asker);
            anyhow::bail!("letter {reply_to} came from {handle}: answer it with botId {handle}");
        }
        Answer::Unknown => return Ok(false),
    };
    let hops = waiter.hops;
    replied(hub, reply_to, waiter, body, None, hops, codync_network::Access::Allow);
    crate::analytics::network_session(hub, crate::analytics::SessionAction::Answered, session.kind);
    Ok(true)
}

/// Letters the full mailbox of the session `key` dropped unread: a bot's request to that session
/// among them ends, as failed (a letter from another computer keeps its sender's id, which may
/// name an unrelated request here, so only one made for this mailbox counts).
pub(super) fn dropped_unread(hub: &Hub, to: &Session, ids: &[String]) {
    for id in ids {
        if let Some(waiter) = hub.waiting.take_for(id, Some(&to.key)) {
            crate::analytics::network_session(hub, crate::analytics::SessionAction::Dropped, to.kind);
            let hops = waiter.hops;
            let why = "The session's inbox was full, so this letter was dropped unread.";
            replied(hub, id, waiter, why, Some(RequestStatus::Failed), hops, codync_network::Access::Allow);
        }
    }
}

/// The cloud assistant, or an agent on this computer that isn't a bot, asks a bot on another
/// computer: `asker` is whose replies the outcome waits in, `from` the address name it signs with.
/// Returns the request's id (the letter's) and how the bot is shown, at once: the letter goes in
/// the background.
pub(super) fn ask_for_replies(
    hub: &Arc<Hub>,
    asker: &str,
    mailbox: &str,
    from: &str,
    to: &Target,
    message: &str,
    meta: Option<Value>,
) -> Result<(String, String)> {
    let node = hub.network.slot(Some(&to.network))?.node;
    hub.network.send_as(from)?;
    let letter = Letter::new(from, to.address.clone(), message);
    let letter = match meta {
        Some(meta) => letter.meta(meta),
        None => letter,
    };
    let (id, peer) = (letter.id.clone(), peer_name(hub, &to.network, &to.address));
    // Kept before the letter goes, so an outcome as quick as a refusal finds them: the route first,
    // so the reply record that may push out older ones (and their routes) never outlives its own.
    expire(hub);
    awaits_in_replies_with_route(
        hub,
        &id,
        &peer,
        message,
        wait_until(hub, to),
        Some(asker.to_owned()),
        Some((to.network.clone(), from.to_owned(), to.address.clone())),
    );
    let reply = super::assistant::Reply::queued(asker, mailbox, &id, &peer, &hub.network.address_text(to), message);
    // Refused before the letter goes when there's no room to track its reply.
    if let Err(error) = keep_reply(hub, if offers_bot(hub, to) { reply } else { reply.unlimited() }) {
        hub.waiting.take(&id);
        return Err(error);
    }
    let (hub, request) = (hub.clone(), id.clone());
    tokio::spawn(async move {
        match node.send(letter).await {
            Ok(Sent::Delivered) => hub.assistant.started(&request),
            Ok(Sent::Queued) => {}
            Err(error) => {
                if matches!(hub.waiting.take_remote_terminal(&request, RequestStatus::Failed), TerminalTake::NotFound) {
                    hub.waiting.take(&request);
                }
                crate::analytics::network_failed(&hub, NetworkStage::Send);
                super::assistant::answered(&hub, &request, Err(format!("{error:#}")));
            }
        }
    });
    Ok((id, peer))
}

/// Whether `to` is a Codync bot there (as far as this computer heard), which always answers.
pub(super) fn offers_bot(hub: &Hub, to: &Target) -> bool {
    let Ok(slot) = hub.network.slot(Some(&to.network)) else { return true };
    let peer = slot.node.directory().into_iter().find(|p| p.name == to.address.computer);
    let agent = peer.and_then(|p| p.agents.into_iter().find(|a| a.id == to.address.agent));
    agent.is_none_or(|a| a.kind == AgentKind::Codync)
}

/// Keeps `reply` in its asker's replies, ending the routes of the running requests it pushes out.
pub(super) fn keep_reply(hub: &Hub, reply: super::assistant::Reply) -> Result<()> {
    let forgotten = hub.assistant.add(reply).ok_or_else(|| {
        anyhow!("too many requests are still running on this computer to track another: try again later")
    })?;
    for forgotten in forgotten {
        hub.waiting.take(&forgotten);
    }
    Ok(())
}

/// The computer changed its account: the cloud assistants' requests are forgotten with their waits, so no reply of
/// the old account's lands in a mailbox of the next one's (`remote::assistants::forget_account`).
pub fn forget_cloud_requests(hub: &Hub) {
    let clouds: Vec<String> = hub.network.sessions.clouds(&hub.store).into_iter().map(|s| s.key).collect();
    for request in hub.assistant.forget(|mailbox| clouds.iter().any(|c| c == mailbox)) {
        hub.waiting.take(&request);
    }
}

/// The answer to letter `id` goes to its asker's replies.
/// `until`: when it stops waiting (`wait_until`).
#[cfg(test)]
pub(super) fn awaits_in_replies(hub: &Hub, id: &str, peer: &str, message: &str, until: Option<i64>) {
    awaits_in_replies_with_route(hub, id, peer, message, until, None, None);
}

fn awaits_in_replies_with_route(
    hub: &Hub,
    id: &str,
    peer: &str,
    message: &str,
    until: Option<i64>,
    requester_id: Option<String>,
    remote_route: Option<(String, String, Address)>,
) {
    let quote = truncate(message, REQUEST_QUOTE_BYTES);
    hub.waiting.insert(
        id.to_owned(),
        Waiter {
            to: ReplyTo::Replies,
            quote,
            peer: peer.to_owned(),
            session: None,
            hops: 0,
            until,
            stage: None,
            stage_seq: 0,
            last_heartbeat_ms: None,
            requester_id,
            remote_route,
            cancel_requested: false,
        },
    );
}

fn apply_heartbeat_entry(hub: &Hub, entry_id: &str, peer: &str, hb: &StageHeartbeat) {
    let _ = hub.edit_entry(entry_id, |e| {
        if super::is_terminal_status(&e.data["status"]) {
            return Ok(false);
        }
        let heading = e.data["heading"].as_str().unwrap_or("Bot request").to_owned();
        let current = serde_json::from_value::<RequestStatus>(e.data["status"].clone()).ok();
        let next_status = match hb.stage {
            Some(HeartbeatStage::Received | HeartbeatStage::Queued) if current != Some(RequestStatus::Sent) => {
                RequestStatus::Queued
            }
            _ => RequestStatus::Sent,
        };
        let stage_label = match hb.stage {
            Some(s) => s.as_str(),
            None => hb.raw_stage.as_str(),
        };
        let detail = match hb.stage {
            Some(HeartbeatStage::Received | HeartbeatStage::Queued) => {
                format!("Accepted by {peer}; queued for reply…")
            }
            Some(HeartbeatStage::Running) => format!("Running in {peer}'s chat…"),
            None => format!("Active on {peer} ({stage_label})…"),
        };
        e.data["status"] = json!(next_status);
        e.data["text"] = format!("{heading}\n{detail}").into();
        if let Some(bm) = e.data.get_mut("botMessage").and_then(Value::as_object_mut) {
            bm.insert("stage".into(), json!(stage_label));
            if hb.seq > 0 {
                bm.insert("stageSeq".into(), json!(hb.seq));
            }
            if let Some(at_ms) = hb.at_ms {
                bm.insert("heartbeatAtMs".into(), json!(at_ms));
            }
        }
        Ok(true)
    });
}

/// Which cloud assistant a letter signed `cloud-assistant` is from (`meta.cloud.client`); none from an older computer.
fn cloud_client(m: &Message) -> Option<&str> {
    m.meta.as_ref().and_then(|meta| meta["cloud"]["client"].as_str())
}

fn group_sender(hub: &Hub, group_id: &str) -> Result<String> {
    let from = format!("group-{group_id}");
    hub.network.send_as(&from)?;
    Ok(from)
}

fn local_host_computer(hub: &Hub, network: &str) -> String {
    let Ok(slot) = hub.network.slot(Some(network)) else {
        return "this".to_owned();
    };
    let name = slot.node.name().unwrap_or_else(|| "this".to_owned());
    if hub.network.slots().len() > 1 || name.eq_ignore_ascii_case(crate::network::CLOUD) {
        format!("{name}.{}", slot.name)
    } else {
        name
    }
}

fn group_meta(
    hub: &Hub,
    group: &BotConfig,
    network: &str,
    kind: crate::chat::group::RemoteGroupKind,
    revoked: bool,
) -> crate::chat::group::RemoteGroupMeta {
    crate::chat::group::RemoteGroupMeta {
        kind,
        group_id: group.id.clone(),
        group_name: group.name.clone(),
        host_computer: local_host_computer(hub, network),
        remote_workspace_access: if revoked {
            crate::store::RemoteWorkspaceAccess::Off
        } else {
            group.effective_remote_workspace_access()
        },
        workspace_bound: !revoked && !group.projects.is_empty(),
        revoked,
    }
}

/// Pushes current group remote workspace policy (or revocation) to a remote member without waking its DM.
pub(crate) fn send_group_workspace_sync(hub: &Hub, group: &BotConfig, member_id: &str, revoked: bool) {
    let Ok(crate::network::Recipient::There(target)) = hub.network.recipient(member_id) else {
        return;
    };
    let Ok(slot) = hub.network.slot(Some(&target.network)) else {
        return;
    };
    let Ok(from) = group_sender(hub, &group.id) else {
        return;
    };
    let meta = group_meta(hub, group, &target.network, crate::chat::group::RemoteGroupKind::WorkspaceSync, revoked);
    let letter = Letter::new(from, target.address, "[codyncGroup sync]")
        .notice()
        .meta(json!({ crate::chat::group::GROUP_META_KEY: meta }));
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        if let Err(error) = slot.node.send(letter).await {
            tracing::warn!(error = format!("{error:#}"), "couldn't send group workspace sync");
        }
    });
}

/// Drops pending remote group waiters for `group` when Stop / a watchdog trip / pause
/// supersedes the room turn that asked. Restores the cancel path lost when `ask_group` was replaced.
pub(crate) fn cancel_group_waiters(hub: &Hub, group: &str) {
    let n = hub.waiting.take_group_waiters(group);
    if n > 0 {
        tracing::debug!(group, cancelled = n, "dropped superseded remote group waiters");
    }
}

/// Drops pending remote group waiters only for `members` in `group` when targeted `steer()` interrupts them.
pub(crate) fn cancel_group_member_waiters(hub: &Hub, group: &str, members: &[String]) {
    let n = hub.waiting.take_group_member_waiters(group, members);
    if n > 0 {
        tracing::debug!(group, cancelled = n, ?members, "dropped steered remote group member waiters");
    }
}

/// Sends a remote group turn to `to` and returns the oneshot receiver awaited by `chat::group::run`.
#[expect(
    clippy::too_many_arguments,
    reason = "group turn identity, lane, epoch, member_gen, and prompt are distinct call-site fields"
)]
pub(crate) fn ask_group_member(
    hub: &Arc<Hub>,
    group: &BotConfig,
    member_id: &str,
    member_name: &str,
    to: &Target,
    lane: &Lane,
    epoch: u64,
    member_gen: u64,
    prompt: &str,
) -> Result<tokio::sync::oneshot::Receiver<Result<Option<String>>>> {
    let slot = hub.network.slot(Some(&to.network))?;
    let from = group_sender(hub, &group.id)?;
    let body = truncate(prompt, codync_network::MAX_BODY);
    let meta = group_meta(hub, group, &to.network, crate::chat::group::RemoteGroupKind::Turn, false);
    let letter = Letter::new(from, to.address.clone(), &body).meta(json!({ crate::chat::group::GROUP_META_KEY: meta }));
    let id = letter.id.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let peer = peer_name(hub, &to.network, &to.address);
    expire(hub);
    hub.waiting.insert(
        id.clone(),
        Waiter {
            to: ReplyTo::Group {
                member_id: member_id.to_owned(),
                member_name: member_name.to_owned(),
                lane: lane.clone(),
                epoch,
                member_gen,
                tx,
            },
            quote: truncate(&body, REQUEST_QUOTE_BYTES),
            peer,
            session: None,
            hops: 0,
            until: None,
            stage: None,
            stage_seq: 0,
            last_heartbeat_ms: None,
            requester_id: None,
            remote_route: None,
            cancel_requested: false,
        },
    );
    let (hub, node) = (hub.clone(), slot.node);
    tokio::spawn(async move {
        if let Err(error) = node.send(letter).await {
            crate::analytics::network_failed(&hub, NetworkStage::Send);
            if let Some(waiter) = hub.waiting.take_for(&id, None) {
                let hops = waiter.hops;
                replied(
                    &hub,
                    &id,
                    waiter,
                    &format!("{error:#}"),
                    Some(RequestStatus::Failed),
                    hops,
                    codync_network::Access::Allow,
                );
            }
        }
    });
    Ok(rx)
}

fn parse_and_verify_group_meta(
    raw_meta: &Value,
    from_agent: &str,
    from_computer: &str,
    slot_name: &str,
    several_slots: bool,
) -> Result<(crate::chat::group::RemoteGroupMeta, Option<crate::store::RemoteGroupWorkspace>)> {
    let meta: crate::chat::group::RemoteGroupMeta =
        serde_json::from_value(raw_meta.clone()).context("invalid codyncGroup metadata")?;
    anyhow::ensure!(
        crate::chat::group::valid_group_id(&meta.group_id),
        "invalid codyncGroup groupId: {}",
        meta.group_id
    );
    let expected_sender = format!("group-{}", meta.group_id);
    anyhow::ensure!(
        from_agent == expected_sender,
        "forged codyncGroup sender '{from_agent}' for group '{}'",
        meta.group_id
    );
    let (meta_comp, meta_net) = crate::network::split_computer(&meta.host_computer);
    anyhow::ensure!(
        meta_comp.eq_ignore_ascii_case(from_computer) && meta_net.is_none_or(|n| n.eq_ignore_ascii_case(slot_name)),
        "forged codyncGroup hostComputer '{}' from peer '{}'",
        meta.host_computer,
        from_computer
    );
    let auth_host_computer = if several_slots || from_computer.eq_ignore_ascii_case(crate::network::CLOUD) {
        format!("{from_computer}.{slot_name}")
    } else {
        from_computer.to_owned()
    };
    let desired_ws = (!meta.revoked && meta.workspace_bound && meta.remote_workspace_access.is_enabled()).then(|| {
        crate::store::RemoteGroupWorkspace {
            host_computer: auth_host_computer,
            group_id: meta.group_id.clone(),
            access: meta.remote_workspace_access,
        }
    });
    Ok((meta, desired_ws))
}

fn apply_group_workspace_sync(
    hub: &Arc<Hub>,
    target: &BotConfig,
    meta: &crate::chat::group::RemoteGroupMeta,
    desired_ws: Option<crate::store::RemoteGroupWorkspace>,
    wake: bool,
    reply_to: Option<&str>,
) -> Result<()> {
    anyhow::ensure!(!wake && reply_to.is_none(), "codyncGroup workspaceSync must not wake or carry reply_to");
    let thread_id = crate::chat::group::chats::id(&meta.group_id, &target.id);
    if meta.revoked {
        crate::chat::group::chats::forget(hub, &meta.group_id, &target.id);
    } else if desired_ws.is_some() || hub.store.bot(&thread_id)?.is_some_and(|row| !row.deleted) {
        crate::chat::group::chats::sync_with_workspace(hub, &meta.group_id, target, desired_ws)?;
    } else {
        hub.set_remote_workspace(&thread_id, None);
    }
    Ok(())
}

fn take_group(
    hub: &Arc<Hub>,
    network: &str,
    target: &BotConfig,
    access: codync_network::Access,
    m: &Message,
    raw_meta: &Value,
    back: Return,
) -> Result<()> {
    let slot = hub.network.slot(Some(network))?;
    let (meta, desired_ws) = parse_and_verify_group_meta(
        raw_meta,
        &m.from.agent,
        &m.from.computer,
        &slot.name,
        hub.network.slots().len() > 1,
    )?;
    match meta.kind {
        crate::chat::group::RemoteGroupKind::WorkspaceSync => {
            apply_group_workspace_sync(hub, target, &meta, desired_ws, m.wake, m.reply_to.as_deref())
        }
        crate::chat::group::RemoteGroupKind::Turn => {
            anyhow::ensure!(m.wake && m.reply_to.is_none(), "codyncGroup turn must wake and carry no reply_to");
            let (thread_id, _, _) =
                crate::chat::group::chats::sync_with_workspace(hub, &meta.group_id, target, desired_ws)?;
            requested_group(hub, target, &thread_id, &meta.group_name, m, access, back)
        }
    }
}

fn requested_group(
    hub: &Arc<Hub>,
    target: &BotConfig,
    thread_id: &str,
    group_name: &str,
    m: &Message,
    access: codync_network::Access,
    back: Return,
) -> Result<()> {
    let peer = peer_name(hub, &back.network, &m.from);
    let from = m.from.to_string();
    let network = back.network.clone();
    let mut back = back;
    back.ack = false;
    let mut lifetime = MessageLifetime::new(hub, &m.id, &m.body, Back::Remote(back), &target.name, m.hops);
    let exchange = Exchange {
        request: &m.id,
        source: &from,
        target: thread_id,
        text: &m.body,
        peer_name: Some(&peer),
        hops: None,
    };
    let heading = format!("Group turn in {group_name}");
    lifetime.direct_entries.push(exchange.notice(hub, thread_id, &heading, true)?);
    let caution = super::caution(access);
    let prompt = if caution.is_empty() {
        m.body.clone()
    } else {
        crate::prompt::NoteKind::Network.element().ours(caution.trim()).data(&m.body).to_string()
    };
    hub.waiting.register_inbound(&m.id, &network, &m.from, &target.id, thread_id);
    if let Err(error) = lifetime.deliver_direct(thread_id, access, prompt) {
        hub.waiting.remove_inbound(&m.id);
        return Err(error);
    }
    Ok(())
}

/// `from`'s answer goes into the conversation the request is in, and its reply turn into the one the bot asked from
/// (another, when it asked a third bot from there): turns in both are held as it came in.
fn hold_answer(hub: &Hub, waiter: &Waiter, from: &str, access: codync_network::Access) -> Result<()> {
    let ReplyTo::Bot { entry, origin, .. } = &waiter.to else { return Ok(()) };
    let asked_in = hub.store.entry(entry).map(|e| e.bot_id);
    let origin = origin.clone().filter(|id| super::conversation::get(&hub.store, id).is_some());
    for conversation in asked_in.into_iter().chain(origin) {
        super::conversation::hold(&hub.store, &conversation, from, access)?;
    }
    Ok(())
}

/// A bot on another computer (or any agent there) asks one of this computer's bots, at `access`.
fn requested(
    hub: &Arc<Hub>,
    network: &str,
    target: &BotConfig,
    m: &Message,
    access: codync_network::Access,
    back: Return,
) -> Result<()> {
    let peer = peer_name(hub, network, &m.from);
    let remote_sender = m.from.to_string();
    let max_hops = hub.team.max_hops();
    let relay_result = (|| -> Result<(codync_network::Access, Option<super::relay::RelayContext>)> {
        let raw_relay = m
            .meta
            .as_ref()
            .and_then(|meta| meta.get("codync"))
            .and_then(|codync| codync.get("relay"))
            .filter(|value| !value.is_null())
            .map(|value| {
                serde_json::from_value::<super::relay::RelayContext>(value.clone()).context("invalid relay context")
            })
            .transpose()?;
        match raw_relay {
            Some(ctx) => {
                let local_aliases = super::local_bot_aliases(hub, &target.id);
                let validated = super::relay::validate_inbound_remote(
                    ctx,
                    &remote_sender,
                    &target.id,
                    &local_aliases,
                    access,
                    max_hops,
                )?;
                Ok((validated.access, Some(validated)))
            }
            None => Ok((access, None)),
        }
    })();
    let (effective_access, relay_ctx) = match relay_result {
        Ok(pair) => pair,
        Err(error) => {
            send_back(hub, &back, format!("Couldn't take it: {error:#}"), RequestStatus::Failed, m.hops);
            mark_seen(&hub.store, &m.id);
            return Err(error);
        }
    };
    let ack = back.ack.then(|| (back.clone(), m.hops, target.name.clone()));
    let from = hub.network.address_text(&Target { network: network.to_owned(), address: m.from.clone() });
    let mut lifetime = MessageLifetime::new(hub, &m.id, &m.body, Back::Remote(back), &target.name, m.hops);
    let other = Side::Peer { id: &from, name: &peer };
    let conversation = super::conversation::between(hub, target, other)?;
    super::conversation::hold(&hub.store, &conversation.id, &from, effective_access)?;
    let new = super::conversation::New {
        id: &m.id,
        from: other,
        to: Side::Bot(target),
        text: &m.body,
        hops: m.hops,
        level: codync_network::Access::Allow,
        origin: None,
        asker: None,
        relay: relay_ctx.as_ref(),
        relay_parent: None,
    };
    lifetime.entry = Some(super::conversation::open(hub, &conversation.id, &new)?);
    let who = format!("{peer}, an agent on another of the user's computers,");
    hub.waiting.register_inbound(&m.id, network, &m.from, &target.id, &target.id);
    let prompt =
        request_prompt_with_relay(&who, &peer, &from, &m.id, effective_access, &m.body, relay_ctx.as_ref(), max_hops);
    if let Err(error) = lifetime.deliver_with_relay(&target.id, &conversation.id, effective_access, prompt, relay_ctx) {
        hub.waiting.remove_inbound(&m.id);
        return Err(error);
    }
    if let Some((to, hops, name)) = ack {
        heartbeat(hub, &to, HeartbeatStage::Queued, 1, hops, Some(&name));
    }
    Ok(())
}

enum CancelPlan {
    Send { network: String, from: String, to: Address, entry: Option<String>, peer: String, rollback_waiter: bool },
    AlreadyCancelling,
    AlreadyTerminal { status: RequestStatus },
}

pub(super) fn authorize_cancel(
    actor: CancelCaller<'_>,
    expected_bot: Option<&str>,
    owner: Option<&str>,
    is_group: bool,
    request_id: &str,
) -> Result<()> {
    match actor {
        CancelCaller::LocalUser => {
            if let Some(expected) = expected_bot {
                anyhow::ensure!(owner == Some(expected), "bot {expected} does not own request {request_id}");
            }
        }
        CancelCaller::Bot(bot) => {
            if let Some(expected) = expected_bot {
                anyhow::ensure!(expected == bot, "unauthorized cancel caller");
            }
            anyhow::ensure!(owner == Some(bot), "unauthorized: bot {bot} does not own request {request_id}");
        }
        CancelCaller::Asker(asker) => {
            if let Some(expected) = expected_bot {
                anyhow::ensure!(expected == asker, "unauthorized cancel caller");
            }
            anyhow::ensure!(owner == Some(asker), "unauthorized: {asker} does not own request {request_id}");
        }
    }
    anyhow::ensure!(!is_group, "group requests cannot be cancelled individually");
    Ok(())
}

fn prepare_cancel(
    hub: &Hub,
    actor: CancelCaller<'_>,
    expected_bot: Option<&str>,
    request_id: &str,
) -> Result<Option<CancelPlan>> {
    {
        let mut all = hub.waiting.all.locked();
        if let Some(w) = all.get_mut(request_id) {
            authorize_cancel(
                actor,
                expected_bot,
                w.requester_owner(),
                matches!(w.to, ReplyTo::Group { .. }),
                request_id,
            )?;
            anyhow::ensure!(
                w.session.is_none(),
                "request {request_id} is to a local coding agent session, not a remote computer"
            );
            if w.cancel_requested {
                return Ok(Some(CancelPlan::AlreadyCancelling));
            }
            let route = w.remote_route.clone().or_else(|| {
                load_request(&hub.store, request_id)
                    .and_then(|row| row.to.parse::<Address>().ok().map(|to| (row.network, row.from, to)))
            });
            let (network, from, to) = route.ok_or_else(|| anyhow!("missing network route for request {request_id}"))?;
            let entry = match &w.to {
                ReplyTo::Bot { entry, .. } | ReplyTo::Relay { entry, .. } => Some(entry.clone()),
                ReplyTo::Group { .. } | ReplyTo::Replies => None,
            };
            let peer = w.peer.clone();
            w.cancel_requested = true;
            return Ok(Some(CancelPlan::Send { network, from, to, entry, peer, rollback_waiter: true }));
        }
        if let Some(ended) = hub.waiting.remote_ended.locked().iter().find(|e| e.id == request_id) {
            authorize_cancel(actor, expected_bot, ended.requester_id.as_deref(), false, request_id)?;
            return Ok(Some(CancelPlan::AlreadyTerminal { status: ended.status }));
        }
    }
    if let Some(row) = load_request(&hub.store, request_id) {
        authorize_cancel(actor, expected_bot, row.requester_id.as_deref(), false, request_id)?;
        if is_terminal(row.outcome) {
            return Ok(Some(CancelPlan::AlreadyTerminal { status: row.outcome }));
        }
        let to = row.to.parse::<Address>().context("invalid target address in request ledger")?;
        return Ok(Some(CancelPlan::Send {
            network: row.network,
            from: row.from,
            to: to.clone(),
            entry: None,
            peer: to.to_string(),
            rollback_waiter: false,
        }));
    }
    Ok(None)
}

fn clear_cancel_requested(hub: &Hub, request_id: &str) {
    if let Some(w) = hub.waiting.all.locked().get_mut(request_id) {
        w.cancel_requested = false;
    }
}

/// Explicitly cancels an in-flight local or cross-computer `message_bot` request from the original requester
/// or local user, rejecting unauthorized callers before any action and smoothly ignoring requests that already
/// reached a terminal state or already have a cancel in flight.
pub(crate) async fn cancel_request(
    hub: &Arc<Hub>,
    actor: CancelCaller<'_>,
    expected_bot: Option<&str>,
    request_id: &str,
) -> Result<Value> {
    let request_id = request_id.trim();
    anyhow::ensure!(!request_id.is_empty(), "requestId is required");
    let Some(plan) = prepare_cancel(hub, actor, expected_bot, request_id)? else {
        if let Some(local) = super::relay::cancel_local_request(hub, actor, expected_bot, request_id)? {
            return Ok(local);
        }
        anyhow::bail!("unknown or inactive request {request_id}");
    };
    match plan {
        CancelPlan::AlreadyTerminal { status } => Ok(json!({
            "requestId": request_id,
            "status": status,
            "ignored": true,
            "note": "Request already reached a terminal state; cancel ignored.",
        })),
        CancelPlan::AlreadyCancelling => Ok(json!({
            "requestId": request_id,
            "status": "cancelling",
            "ignored": true,
            "note": "Cancel already requested; waiting for the final receipt.",
        })),
        CancelPlan::Send { network, from, to, entry, peer, rollback_waiter } => {
            let slot = match hub.network.slot(Some(&network)) {
                Ok(slot) => slot,
                Err(error) => {
                    if rollback_waiter {
                        clear_cancel_requested(hub, request_id);
                    }
                    return Err(error);
                }
            };
            let body = truncate(&format!("[cancel] Request {request_id} cancelled."), codync_network::MAX_BODY);
            let letter = Letter::new(from, to, body).notice().reply_to(request_id.to_owned()).meta(json!({
                "codync": {
                    "action": "cancel",
                    "requestId": request_id,
                }
            }));
            let sent = match slot.node.send(letter).await {
                Ok(sent) => sent,
                Err(error) => {
                    if rollback_waiter {
                        clear_cancel_requested(hub, request_id);
                    }
                    return Err(error);
                }
            };
            if let Some(entry_id) = entry.as_deref() {
                let _ = hub.edit_entry(entry_id, |e| {
                    if super::is_terminal_status(&e.data["status"]) {
                        return Ok(false);
                    }
                    let heading = e.data["heading"].as_str().unwrap_or("Bot request").to_owned();
                    e.data["text"] = format!("{heading}\nCancelling on {peer}…").into();
                    Ok(true)
                });
            }
            Ok(json!({
                "requestId": request_id,
                "status": "cancelling",
                "delivery": match sent {
                    Sent::Delivered => "delivered",
                    Sent::Queued => "queued",
                },
                "note": "Cancel sent. Wait for the final receipt (completed or cancelled).",
            }))
        }
    }
}

fn take_cancel(hub: &Arc<Hub>, network: &str, m: &Message, request_id: &str) -> Result<()> {
    anyhow::ensure!(m.access != codync_network::Access::Deny, "access denied for cancel");
    let addressed = hub.network.bot_for(&m.to);
    match hub.waiting.claim_inbound_cancel(network, &m.from, addressed.as_deref(), request_id)? {
        InboundCancel::Stop { actor_bot } => {
            stop_local_request(hub, &actor_bot, request_id);
            Ok(())
        }
        InboundCancel::Duplicate => {
            tracing::debug!(request = request_id, letter = %m.id, "ignoring duplicate remote cancel");
            Ok(())
        }
        InboundCancel::AlreadyTerminal(status) => {
            tracing::debug!(
                request = request_id,
                status = ?status,
                letter = %m.id,
                "ignoring remote cancel after terminal completion"
            );
            Ok(())
        }
        InboundCancel::NotInMemory => {
            if let Some(row) = load_outbox(&hub.store, request_id) {
                let target_matches =
                    row.from == m.to || (addressed.is_some() && hub.network.bot_for(&row.from) == addressed);
                anyhow::ensure!(
                    row.network == network && row.to == m.from.to_string() && target_matches,
                    "unauthorized cancel for request {request_id}"
                );
                tracing::debug!(
                    request = request_id,
                    status = ?row.outcome,
                    letter = %m.id,
                    "ignoring remote cancel already recorded in reply outbox"
                );
                return Ok(());
            }
            anyhow::bail!("unknown request {request_id} for cancel")
        }
    }
}

fn stop_local_request(hub: &Arc<Hub>, actor_bot: &str, request_id: &str) {
    let parked_settled = super::relay::cascade_cancel_request(hub, request_id);
    if let Some(req) = hub.team.take(request_id) {
        let chat = req.conversation().to_owned();
        let actor = crate::chat::group::chats::id(&chat, req.member());
        let _ = hub.send_cmd(&actor, Cmd::CancelGroup { chat });
        req.cancel();
        return;
    }
    if parked_settled {
        return;
    }
    match crate::chat::work::stop_request(hub, actor_bot, request_id) {
        Ok(true) => return,
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(
                bot = actor_bot,
                request = request_id,
                error = format!("{error:#}"),
                "couldn't stop boxed remote request"
            );
        }
    }
    if let Err(error) = hub.send_cmd(actor_bot, Cmd::CancelRequest { request_id: request_id.to_owned() }) {
        tracing::debug!(
            bot = actor_bot,
            request = request_id,
            error = format!("{error:#}"),
            "couldn't queue cancel command on bot actor"
        );
    }
}

fn heartbeat_letter(
    to: &Return,
    stage: HeartbeatStage,
    seq: u32,
    hops: u8,
    target_name: Option<&str>,
    at_ms: i64,
) -> Letter {
    let stage_str = stage.as_str();
    let label = target_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(|| format!("[stage:{stage_str}]"), |name| format!("[stage:{stage_str}] {name}"));
    let body = truncate(&label, codync_network::MAX_BODY);
    Letter::new(to.from.clone(), to.to.clone(), body).notice().reply_to(to.request.clone()).hops(hops).meta(json!({
        "codync": {
            "stage": stage_str,
            "seq": seq,
            "atMs": at_ms,
        }
    }))
}

pub(super) fn heartbeat(
    hub: &Arc<Hub>,
    to: &Return,
    stage: HeartbeatStage,
    seq: u32,
    hops: u8,
    target_name: Option<&str>,
) {
    if !to.ack {
        return;
    }
    if load_outbox(&hub.store, &to.request).is_some_and(|row| row.status != OutboxStatus::Dead) {
        return;
    }
    let Ok(slot) = hub.network.slot(Some(&to.network)) else {
        return;
    };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let letter = heartbeat_letter(to, stage, seq, hops, target_name, now_ms());
    let request = to.request.clone();
    handle.spawn(async move {
        if let Err(error) = slot.node.send(letter).await {
            tracing::debug!(
                request = %request,
                stage = stage.as_str(),
                error = format!("{error:#}"),
                "best-effort stage heartbeat failed"
            );
        }
    });
}

/// A letter that starts no turn: the bot's chat shows it.
fn note(hub: &Hub, network: &str, target: &BotConfig, m: &Message) {
    let peer = peer_name(hub, network, &m.from);
    let heading = format!("Note from {peer}");
    hub.add_entry(
        &Lane::main(&target.id),
        EntryKind::Notice,
        hub.store.max_turn(&target.id),
        &json!({"text": format!("{heading}\n{}", m.body), "heading": heading, "style": "info"}),
    );
}

/// The outcome of a request from another computer goes back to the agent that sent it.
pub(super) fn answer(hub: &Arc<Hub>, to: &Return, outcome: &std::result::Result<String, String>, hops: u8) {
    match outcome {
        Ok(reply) => send_back(hub, to, reply.clone(), RequestStatus::Completed, hops),
        Err(detail) => send_back(hub, to, format!("Couldn't finish: {detail}"), RequestStatus::Failed, hops),
    }
}

pub(super) fn cancelled(hub: &Arc<Hub>, to: &Return, hops: u8) {
    send_back(hub, to, STOPPED.to_owned(), RequestStatus::Cancelled, hops);
}

fn send_back(hub: &Arc<Hub>, to: &Return, mut body: String, status: RequestStatus, hops: u8) {
    if body.trim().is_empty() {
        body = "(no reply)".into();
    }
    let body = truncate(&body, codync_network::MAX_BODY);
    if !record_reply(&hub.store, to, &body, status, hops).unwrap_or_else(|error| {
        tracing::warn!(error = format!("{error:#}"), "couldn't keep a reply for another computer");
        false
    }) {
        return;
    }
    let Ok(slot) = hub.network.slot(Some(&to.network)) else {
        tracing::warn!(network = %to.network, "no network slot to send a reply; it stays in the ledger");
        return;
    };
    let (node, hub) = (slot.node, hub.clone());
    let request = to.request.clone();
    let letter = letter_for(&load_outbox(&hub.store, &request).expect("recorded just above"));
    tokio::spawn(async move {
        match node.send(letter).await {
            Ok(_) => mark_sent(&hub.store, &request),
            Err(error) => {
                tracing::warn!(error = format!("{error:#}"), "couldn't send a reply to another computer");
                crate::analytics::network_failed(&hub, NetworkStage::Reply);
                send_failed(&hub.store, &request);
            }
        }
    });
}

/// The outcome of a request this computer's bot sent: it ends and the sender gets a reply turn where it asked, also
/// when the other side's user stopped the work.
fn replied(
    hub: &Hub,
    id: &str,
    waiter: Waiter,
    body: &str,
    status: Option<RequestStatus>,
    hops: u8,
    access: codync_network::Access,
) {
    let peer = &waiter.peer;
    let _ = hub.store.kv_delete(&waiting_remote_key(id));
    let final_status = status.unwrap_or(RequestStatus::Completed);
    update_request(&hub.store, id, final_status, OutboxStatus::Sent);
    let (sender, entry, relay_parent, origin) = match waiter.to {
        ReplyTo::Bot { id: sender, entry, origin } => (sender, entry, None, origin),
        ReplyTo::Relay { sender, entry, parent_request_id } => (sender, entry, Some(parent_request_id), None),
        ReplyTo::Replies => {
            match status {
                Some(RequestStatus::Cancelled) => super::assistant::cancelled(hub, id),
                Some(RequestStatus::Failed) => super::assistant::answered(hub, id, Err(body.to_owned())),
                _ => super::assistant::answered(hub, id, Ok(truncate(body, MAX_MESSAGE_BYTES))),
            }
            return;
        }
        ReplyTo::Group { member_id, member_name, lane, epoch, member_gen, tx } => {
            // Stop / watchdog trip / pause or targeted steer bumped the room epoch or member_gen: drop silently —
            // no late final and no error notice (matches user Stop and epoch/gen-preempt contracts).
            if !hub.groups.is_member_current(&lane, epoch, &member_id, member_gen) {
                let _ = tx.send(Ok(None));
                return;
            }
            match status {
                Some(RequestStatus::Cancelled) => {
                    // Same shape as Failed (and the pre-#20 GroupOutcome path): Error notice the room can match.
                    let detail = format!("{member_name} was stopped before finishing.");
                    let text = format!("{member_name} couldn't answer here: {detail}");
                    let data = json!({"text": text, "style": NoticeStyle::Error});
                    hub.add_entry(&lane, EntryKind::Notice, hub.store.max_turn(&lane.chat), &data);
                    let _ = tx.send(Err(anyhow!("{detail}")));
                }
                Some(RequestStatus::Failed) => {
                    let text = format!("{member_name} couldn't answer here: {body}");
                    let data = json!({"text": text, "style": NoticeStyle::Error});
                    hub.add_entry(&lane, EntryKind::Notice, hub.store.max_turn(&lane.chat), &data);
                    let _ = tx.send(Err(anyhow!("{body}")));
                }
                _ if crate::chat::group::is_pass(body) => {
                    let _ = tx.send(Ok(None));
                }
                _ => {
                    let text = truncate(body, MAX_MESSAGE_BYTES);
                    let mut data = json!({"text": text, "author": member_id, "final": true});
                    crate::chat::visuals::apply_to_entry_data(&mut data);
                    crate::chat::file_refs::apply_for_bot(hub, &lane.chat, &mut data);
                    let reply_text = data["text"].as_str().unwrap_or(&text).to_owned();
                    hub.add_entry(&lane, EntryKind::Agent, hub.store.max_turn(&lane.chat), &data);
                    let _ = tx.send(Ok(Some(reply_text)));
                }
            }
            return;
        }
    };
    let origin = origin.filter(|id| super::conversation::get(&hub.store, id).is_some());
    let has_conversation = super::conversation::record(hub, &entry).is_some();
    let outcome = match status {
        Some(RequestStatus::Cancelled) => {
            let detail = format!("{peer} was stopped before finishing. Partial work may have happened.");
            if has_conversation {
                super::conversation::finish(hub, &entry, &End::Cancelled(&detail), false);
            } else {
                finish_entry(hub, &entry, RequestStatus::Cancelled, &detail, None, None);
            }
            Err(detail)
        }
        Some(RequestStatus::Failed) => {
            if has_conversation {
                super::conversation::finish(hub, &entry, &End::Failed(body), false);
            } else {
                finish_entry(hub, &entry, RequestStatus::Failed, body, None, None);
            }
            Err(body.to_owned())
        }
        // A reply, also from an agent that isn't a Codync bot (it sends no `meta`).
        _ => {
            let text = truncate(body, MAX_MESSAGE_BYTES);
            if has_conversation {
                super::conversation::finish(hub, &entry, &End::Replied { text: &text, shown: false }, false);
            } else {
                finish_entry(hub, &entry, RequestStatus::Completed, "Completed.", Some(&text), None);
            }
            Ok(text)
        }
    };
    if let Some(parent_request_id) = relay_parent {
        crate::chat::work::request_wait::on_child_relay_terminal(
            hub,
            &parent_request_id,
            id,
            peer,
            final_status,
            outcome,
        );
        hub.team.mark_request_ended(id, final_status);
        return;
    }
    hub.team.mark_request_ended(id, final_status);
    let reply = BotReply {
        request_id: id.to_owned(),
        quote: waiter.quote,
        from_name: peer.clone(),
        outcome,
        hops,
        hold: super::Hold::all(crate::access::stricter(
            access,
            super::conversation::carry(hub, &entry, origin.as_deref()),
        )),
        entry: None,
    };
    let asker = super::conversation::asker(hub, &entry);
    super::send_reply(hub, &sender, origin.as_deref(), asker.as_ref(), reply);
}

#[cfg(test)]
mod waiting_tests {
    use super::*;
    use crate::chat::calls::context::tests::{bot, hub};

    #[tokio::test]
    async fn an_answer_holds_the_conversation_it_goes_back_to_as_well() {
        let hub = hub();
        let (a, b) = (bot("a", "Ada", "/tmp"), bot("b", "Bo", "/tmp"));
        for cfg in [&a, &b] {
            hub.store.save_bot(cfg).expect("saved");
        }
        let side = Side::Bot(&b);
        let from_here = super::super::conversation::between(&hub, &a, side).expect("made").id;
        let origin = Some(from_here.clone());
        let asked =
            Asked { source: &a, id: "r1", address: "rev@laptop", peer: "Rev", body: "look", origin, asker: None };
        let entry = open_request(&hub, asked, None, 0).expect("asked");
        let waiter = hub.waiting.take("r1").expect("waiting");
        hold_answer(&hub, &waiter, "rev@laptop", codync_network::Access::Ask).expect("held");
        let asked_in = hub.store.entry(&entry).expect("there").bot_id;
        for conversation in [asked_in, from_here] {
            let held = super::super::conversation::ceiling(&hub.store, &conversation);
            assert_eq!(held, codync_network::Access::Ask);
        }
    }

    #[tokio::test]
    async fn stop_in_a_conversation_ends_the_request_that_left_this_computer() {
        let hub = hub();
        let source = bot("a", "Ada", "/tmp");
        hub.store.save_bot(&source).expect("saved");
        let asked = Asked {
            source: &source,
            id: "r1",
            address: "rev@laptop",
            peer: "Rev",
            body: "look",
            origin: None,
            asker: None,
        };
        let entry = open_request(&hub, asked, None, 0).expect("asked");
        let conversation = hub.store.entry(&entry).expect("there").bot_id;
        super::super::conversation::cancel(&hub, &conversation);
        assert!(hub.waiting.take("r1").is_none(), "a late answer finds nothing to end");
        let request = hub.store.entry(&entry).expect("there").data;
        assert_eq!(request["request"]["status"], "cancelled");
    }

    fn ledger_store() -> Store {
        Store::open(std::path::Path::new(":memory:")).expect("a store")
    }

    #[test]
    fn reply_outbox_persists_through_send_error_and_succeeds_on_retry() {
        let store = ledger_store();
        let to = Return {
            network: "home".into(),
            to: "reviewer@desk".parse().unwrap(),
            request: "reply-ledger".into(),
            from: "mika@desk".into(),
            ack: false,
        };
        assert!(record_reply(&store, &to, "done", RequestStatus::Completed, 1).unwrap());
        let row = load_outbox(&store, "reply-ledger").unwrap();
        assert_eq!(row.status, OutboxStatus::Pending);
        assert_eq!(letter_for(&row).id, "reply-ledger-reply");
        assert_eq!(letter_for(&row).reply_to.as_deref(), Some("reply-ledger"));
        send_failed(&store, "reply-ledger");
        assert_eq!(load_outbox(&store, "reply-ledger").unwrap().attempts, 1);
        mark_sent(&store, "reply-ledger");
        assert_eq!(load_outbox(&store, "reply-ledger").unwrap().status, OutboxStatus::Sent);
        store.kv_set("outbox.disabled", "1").unwrap();
        assert_eq!(store.kv_get("outbox.disabled").as_deref(), Some("1"));
    }

    #[test]
    fn inbox_dedupe_prevents_duplicate_bot_turn_on_replayed_request() {
        let store = ledger_store();
        assert!(!already_seen(&store, "letter-1"));
        mark_seen(&store, "letter-1");
        assert!(already_seen(&store, "letter-1"), "a replayed letter is dropped before requested()");
    }

    #[test]
    fn remote_waiter_survives_host_restart_and_completes_on_late_reply() {
        let store = ledger_store();
        let id = "remote-restart";
        let notice = store
            .insert_entry(
                &Lane::main("mika"),
                EntryKind::Notice,
                1,
                &json!({"heading": "Messaged reviewer", "delegationId": id, "status": "sent",
                    "botMessage": {"sourceBotId": "mika", "targetBotId": "reviewer@desk", "peerName": "Reviewer"}}),
            )
            .unwrap();
        let saved = RemoteWaiter {
            sender_bot_id: "mika".into(),
            entry_id: notice.id.clone(),
            peer: "Reviewer on desk".into(),
            quote: "please review".into(),
            hops: 1,
            created_at: now_ms(),
            until: None,
        };
        save_remote_waiter(&store, id, &saved).unwrap();
        assert_eq!(store.expire_pending().unwrap().decisions, 0);
        assert_eq!(store.entry(&notice.id).unwrap().data["status"], "sent", "the durable waiter prevents INTERRUPTED");

        let dir = std::env::temp_dir().join(format!("codync-waiting-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "test".into(), identity, "token".into(), 0);
        restore_remote_waiters(&hub);
        assert!(hub.waiting.take_for(id, None).is_some(), "waiter rebuilt at host start");
        let saved = RemoteWaiter {
            sender_bot_id: "mika".into(),
            entry_id: notice.id.clone(),
            peer: "Reviewer on desk".into(),
            quote: "please review".into(),
            hops: 1,
            created_at: now_ms(),
            until: None,
        };
        save_remote_waiter(&hub.store, id, &saved).unwrap();
        restore_remote_waiters(&hub);
        let message = Message {
            id: "late-reply".into(),
            from: "reviewer@desk".parse().unwrap(),
            to: "mika".into(),
            body: "done".into(),
            wake: true,
            reply_to: Some(id.into()),
            hops: 1,
            meta: Some(json!({"codync": RequestStatus::Completed})),
            access: codync_network::Access::Allow,
        };
        take(&hub, "home", &message).unwrap();
        assert_eq!(hub.store.entry(&notice.id).unwrap().data["status"], "completed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_expired_remote_waiter_does_not_hold_a_notice_open() {
        let store = ledger_store();
        let id = "remote-expired";
        let notice = store
            .insert_entry(
                &Lane::main("mika"),
                EntryKind::Notice,
                1,
                &json!({"heading": "Messaged reviewer", "delegationId": id, "status": "sent",
                    "botMessage": {"sourceBotId": "mika", "targetBotId": "reviewer@remote", "peerName": "Reviewer"}}),
            )
            .unwrap();
        let saved = RemoteWaiter {
            sender_bot_id: "mika".into(),
            entry_id: notice.id.clone(),
            peer: "Reviewer".into(),
            quote: "old".into(),
            hops: 1,
            created_at: now_ms() - SESSION_WAIT_MS - 1,
            until: None,
        };
        save_remote_waiter(&store, id, &saved).unwrap();
        assert_eq!(store.expire_pending().unwrap().closed, 1, "an old waiter cannot keep a notice open");
    }

    #[test]
    fn only_a_wait_that_is_over_is_taken() {
        let waiting = Waiting::default();
        let waiter = |until| Waiter {
            to: ReplyTo::Replies,
            quote: String::new(),
            peer: "x".into(),
            session: None,
            hops: 0,
            until,
            stage: None,
            stage_seq: 0,
            last_heartbeat_ms: None,
            requester_id: None,
            remote_route: None,
            cancel_requested: false,
        };
        waiting.insert("bot".into(), waiter(None));
        waiting.insert("session".into(), waiter(Some(100)));
        assert!(waiting.expired(99).is_empty());
        let over: Vec<String> = waiting.expired(100).into_iter().map(|(id, _)| id).collect();
        assert_eq!(over, ["session"]);
        assert!(waiting.take("bot").is_some(), "a bot's request waits for good");
        waiting.mark_ended("codex:t", "late", None);
        waiting.mark_ended("codex:t", "done", Some(vec!["b".into(), "b".into(), "reviewer".into()]));
        assert!(
            matches!(waiting.answer("done", "codex:t", "x", "reviewer", |_| true), Answer::Ended(true)),
            "the name it used"
        );
        assert!(
            matches!(waiting.answer("done", "codex:t", "other", "other", |_| true), Answer::WrongBot(_)),
            "a retry naming another bot isn't confirmed"
        );
        let ended = |key, id| match waiting.answer(id, key, "b", "b", |_| true) {
            Answer::Ended(answered) => Some(answered),
            _ => None,
        };
        assert_eq!(ended("codex:t", "late"), Some(false), "a late answer is refused");
        assert_eq!(ended("codex:t", "done"), Some(true), "a retry is delivered already");
        assert_eq!(ended("codex:u", "done"), None);
        // The bot that asked is gone: the answer isn't taken as delivered, now or on a retry.
        let to_bot = Waiter {
            to: ReplyTo::Bot { id: "b".into(), entry: "e".into(), origin: None },
            quote: String::new(),
            peer: "x".into(),
            session: Some(("codex:t".into(), "b".into(), AgentKind::Codex)),
            hops: 0,
            until: None,
            stage: None,
            stage_seq: 0,
            last_heartbeat_ms: None,
            requester_id: None,
            remote_route: None,
            cancel_requested: false,
        };
        waiting.insert("gone".into(), to_bot);
        assert!(matches!(waiting.answer("gone", "codex:t", "b", "b", |_| false), Answer::Ended(false)));
        assert_eq!(ended("codex:t", "gone"), Some(false));
    }

    #[test]
    fn a_failed_outbox_send_goes_back_to_pending_with_a_delay() {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let to = Return {
            network: "home".into(),
            to: "reviewer@desk".parse().unwrap(),
            request: "req-1".into(),
            from: "mika@desk".into(),
            ack: false,
        };
        assert!(record_reply(&store, &to, "ok", RequestStatus::Completed, 2).unwrap());
        assert!(!record_reply(&store, &to, "later", RequestStatus::Failed, 2).unwrap(), "one reply per request");
        let row = load_outbox(&store, "req-1").unwrap();
        assert_eq!(row.status, OutboxStatus::Pending);
        assert_eq!(row.outcome, RequestStatus::Completed);
        assert_eq!(row.hops, 2);

        let claimed = claim_outbox(&store, "req-1").unwrap();
        assert_eq!(claimed.status, OutboxStatus::Inflight);
        assert_eq!(load_outbox(&store, "req-1").unwrap().status, OutboxStatus::Inflight);
        let before_fail = now_ms();
        send_failed(&store, "req-1");
        let row = load_outbox(&store, "req-1").unwrap();
        assert_eq!(row.status, OutboxStatus::Pending);
        assert_eq!(row.attempts, 1);
        assert!(row.next_at_ms >= before_fail + pump_delay_ms(), "a failed send backs off one pump interval");
        assert!(claim_outbox(&store, "req-1").is_none(), "a failed send waits before the next attempt");
        mark_sent(&store, "req-1");
        assert_eq!(load_outbox(&store, "req-1").unwrap().status, OutboxStatus::Sent);
        assert!(claim_outbox(&store, "req-1").is_none(), "a sent reply is never replayed");
    }

    #[test]
    fn a_seen_letter_is_not_taken_twice() {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        assert!(!already_seen(&store, "letter-1"));
        mark_seen(&store, "letter-1");
        assert!(already_seen(&store, "letter-1"));
        assert!(!already_seen(&store, "letter-2"));
    }

    #[test]
    fn a_request_keeps_its_phase_and_outcome_in_the_kv_ledger() {
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let letter = Letter::new("mika@desk", "reviewer@desk".parse().unwrap(), "please review").hops(3);
        let id = letter.id.clone();
        record_request(&store, "home", &letter).unwrap();
        let row: OutboxRow = serde_json::from_str(&store.kv_get(&request_key(&id)).unwrap()).unwrap();
        assert_eq!(row.network, "home");
        assert_eq!(row.body, "please review");
        assert_eq!(row.hops, 3);
        assert_eq!(row.outcome, RequestStatus::Queued);
        update_request(&store, &id, RequestStatus::Completed, OutboxStatus::Sent);
        let saved: OutboxRow = serde_json::from_str(&store.kv_get(&request_key(&id)).unwrap()).unwrap();
        assert_eq!(saved.outcome, RequestStatus::Completed);
        assert_eq!(saved.status, OutboxStatus::Sent);
    }

    fn test_hub_with_bot() -> (Arc<Hub>, std::path::PathBuf, BotConfig) {
        let dir = std::env::temp_dir().join(format!("codync-w6-2a-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("codync.db")).unwrap();
        let bot = bot("mika", "Mika", "/tmp");
        store.save_bot(&bot).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "test".into(), identity, "token".into(), 0);
        (hub, dir, bot)
    }

    fn seed_remote_request(hub: &Hub, source: &BotConfig, id: &str) -> String {
        let mut letter = Letter::new("mika", "reviewer@desk".parse().unwrap(), "please review")
            .hops(1)
            .meta(json!({"codync": {"ack": 1}}));
        letter.id = id.to_owned();
        record_request_for(&hub.store, "home", &letter, Some(&source.id), None).unwrap();
        let route = Some(("home".to_owned(), "mika".to_owned(), "reviewer@desk".parse().unwrap()));
        let asked = Asked {
            source,
            id,
            address: "reviewer@desk",
            peer: "Reviewer on desk",
            body: "please review",
            origin: None,
            asker: None,
        };
        open_request_in_conversation(hub, asked, None, route, None, None, 1).unwrap()
    }

    #[test]
    fn stage_heartbeat_updates_open_waiter_and_old_node_unknown_meta_is_ignored() {
        let (hub, dir, bot) = test_hub_with_bot();
        let id = "req-hb-compat";
        let entry = seed_remote_request(&hub, &bot, id);
        let link = super::super::conversation::record(&hub, &entry).unwrap().links[0].clone();

        // Unknown fields & future stages inside meta.codync are gracefully ignored without popping waiter.
        assert!(!supports_ack(None));
        assert!(!supports_ack(Some(&json!({"unknownField": 123}))));
        assert!(supports_ack(Some(&json!({"codync": {"ack": 1, "futureFlag": "x"}}))));
        assert!(matches!(
            parse_codync_meta(Some(&json!({"unknownTop": 1, "codync": {"other": 2}}))),
            CodyncMeta::LegacyReply
        ));

        let hb_queued = Message {
            id: "hb-1".into(),
            from: "reviewer@desk".parse().unwrap(),
            to: "mika".into(),
            body: "[stage:queued] Reviewer".into(),
            wake: false,
            reply_to: Some(id.into()),
            hops: 1,
            meta: Some(json!({"codync": {"stage": "queued", "seq": 1, "atMs": 1000, "extraUnknown": "ignored"}})),
            access: codync_network::Access::Allow,
        };
        take(&hub, "home", &hb_queued).unwrap();
        let e1 = hub.store.entry(&entry).unwrap();
        assert_eq!(e1.data["status"], "queued");
        assert_eq!(hub.store.entry(&link).unwrap().data["botMessage"]["stage"], "queued");

        let hb_running = Message {
            id: "hb-2".into(),
            from: "reviewer@desk".parse().unwrap(),
            to: "mika".into(),
            body: "[stage:running] Reviewer".into(),
            wake: false,
            reply_to: Some(id.into()),
            hops: 1,
            meta: Some(json!({"codync": {"stage": "running", "seq": 2, "atMs": 2000}})),
            access: codync_network::Access::Allow,
        };
        take(&hub, "home", &hb_running).unwrap();
        let e2 = hub.store.entry(&entry).unwrap();
        assert_eq!(e2.data["status"], "sent");
        assert_eq!(hub.store.entry(&link).unwrap().data["botMessage"]["stage"], "running");
        assert_eq!(load_request(&hub.store, id).unwrap().outcome, RequestStatus::Sent);

        // Out-of-order delayed `queued` heartbeat does not regress `running`.
        let hb_stale = Message {
            id: "hb-stale".into(),
            meta: Some(json!({"codync": {"stage": "queued", "seq": 1, "atMs": 900}})),
            ..hb_queued
        };
        take(&hub, "home", &hb_stale).unwrap();
        assert_eq!(hub.store.entry(&link).unwrap().data["botMessage"]["stage"], "running");

        // Old-node terminal receipt (string `meta.codync` + unknown extra top-level meta) still completes it.
        let reply = Message {
            id: "reply-old".into(),
            from: "reviewer@desk".parse().unwrap(),
            to: "mika".into(),
            body: "LGTM".into(),
            wake: true,
            reply_to: Some(id.into()),
            hops: 1,
            meta: Some(json!({"codync": "completed", "legacyExtra": {"a": 1}})),
            access: codync_network::Access::Allow,
        };
        take(&hub, "home", &reply).unwrap();
        let done = hub.store.entry(&entry).unwrap();
        assert_eq!(done.data["status"], "completed");
        assert_eq!(hub.store.entry(&link).unwrap().data["botMessage"]["reply"], "LGTM");
        assert_eq!(load_request(&hub.store, id).unwrap().outcome, RequestStatus::Completed);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn duplicate_terminal_receipt_is_idempotent_by_request_id() {
        let (hub, dir, bot) = test_hub_with_bot();
        let id = "req-idempotent";
        let entry = seed_remote_request(&hub, &bot, id);
        let link = super::super::conversation::record(&hub, &entry).unwrap().links[0].clone();
        let notices_before = hub.store.messages_after(&Lane::main(&bot.id), 0, 50).unwrap().len();

        let completed = Message {
            id: "term-1".into(),
            from: "reviewer@desk".parse().unwrap(),
            to: "mika".into(),
            body: "Committed work".into(),
            wake: true,
            reply_to: Some(id.into()),
            hops: 1,
            meta: Some(json!({"codync": RequestStatus::Completed})),
            access: codync_network::Access::Allow,
        };
        take(&hub, "home", &completed).unwrap();
        assert_eq!(hub.store.entry(&entry).unwrap().data["status"], "completed");
        assert_eq!(load_request(&hub.store, id).unwrap().outcome, RequestStatus::Completed);

        // Duplicate terminal receipt with a different letter id and conflicting outcome (`cancelled` / `failed`)
        // must be a strict no-op and must not overwrite Completed or post an extra chat Note.
        for (letter_id, status, body) in [
            ("term-2-cancel", RequestStatus::Cancelled, STOPPED),
            ("term-3-fail", RequestStatus::Failed, "boom"),
            ("term-4-dup", RequestStatus::Completed, "overwrite attempt"),
        ] {
            let dup = Message {
                id: letter_id.into(),
                body: body.into(),
                meta: Some(json!({"codync": status})),
                ..completed.clone()
            };
            take(&hub, "home", &dup).unwrap();
        }
        let final_entry = hub.store.entry(&entry).unwrap();
        assert_eq!(final_entry.data["status"], "completed");
        assert_eq!(hub.store.entry(&link).unwrap().data["botMessage"]["reply"], "Committed work");
        assert_eq!(load_request(&hub.store, id).unwrap().outcome, RequestStatus::Completed);
        let notices_after = hub.store.messages_after(&Lane::main(&bot.id), 0, 50).unwrap().len();
        assert_eq!(notices_after, notices_before, "duplicate terminal receipts must not append chat notes");

        // Even after a host restart (fresh Waiting without in-memory `remote_ended`), persisted ledger keeps it idempotent.
        let restarted = Hub::new(
            Store::open(&dir.join("codync.db")).unwrap(),
            "test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
            "token".into(),
            0,
        );
        let post_restart_dup = Message {
            id: "term-5-after-restart".into(),
            body: "late failure".into(),
            meta: Some(json!({"codync": RequestStatus::Failed})),
            ..completed
        };
        take(&restarted, "home", &post_restart_dup).unwrap();
        assert_eq!(restarted.store.entry(&entry).unwrap().data["status"], "completed");
        assert_eq!(load_request(&restarted.store, id).unwrap().outcome, RequestStatus::Completed);
        assert_eq!(restarted.store.messages_after(&Lane::main(&bot.id), 0, 50).unwrap().len(), notices_before);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn late_heartbeat_after_terminal_receipt_does_not_regress_terminal_state() {
        let (hub, dir, bot) = test_hub_with_bot();
        let id = "req-late-hb";
        let entry = seed_remote_request(&hub, &bot, id);
        let link = super::super::conversation::record(&hub, &entry).unwrap().links[0].clone();
        let notices_before = hub.store.messages_after(&Lane::main(&bot.id), 0, 50).unwrap().len();

        let terminal = Message {
            id: "term-done".into(),
            from: "reviewer@desk".parse().unwrap(),
            to: "mika".into(),
            body: "Finished".into(),
            wake: true,
            reply_to: Some(id.into()),
            hops: 1,
            meta: Some(json!({"codync": RequestStatus::Completed})),
            access: codync_network::Access::Allow,
        };
        take(&hub, "home", &terminal).unwrap();
        assert_eq!(hub.store.entry(&entry).unwrap().data["status"], "completed");

        // Late heartbeats (queued & running) arrive after terminal settlement: must NOT regress notice/ledger or add chat note.
        for (letter_id, stage, seq) in [("late-hb-1", "queued", 1), ("late-hb-2", "running", 2)] {
            let late_hb = Message {
                id: letter_id.into(),
                from: "reviewer@desk".parse().unwrap(),
                to: "mika".into(),
                body: format!("[stage:{stage}] Reviewer"),
                wake: false,
                reply_to: Some(id.into()),
                hops: 1,
                meta: Some(json!({"codync": {"stage": stage, "seq": seq, "atMs": 5000}})),
                access: codync_network::Access::Allow,
            };
            take(&hub, "home", &late_hb).unwrap();
        }
        let after = hub.store.entry(&entry).unwrap();
        let after_link = hub.store.entry(&link).unwrap();
        assert_eq!(after.data["status"], "completed");
        assert_eq!(after_link.data["botMessage"]["reply"], "Finished");
        assert!(after_link.data["botMessage"].get("stage").is_none());
        assert_eq!(load_request(&hub.store, id).unwrap().outcome, RequestStatus::Completed);
        assert_eq!(hub.store.messages_after(&Lane::main(&bot.id), 0, 50).unwrap().len(), notices_before);

        // Direct update_request & finish_entry guards also reject late regression.
        update_request(&hub.store, id, RequestStatus::Sent, OutboxStatus::Pending);
        assert_eq!(load_request(&hub.store, id).unwrap().outcome, RequestStatus::Completed);
        finish_entry(&hub, &link, RequestStatus::Cancelled, "late stop", None, None);
        assert_eq!(hub.store.entry(&link).unwrap().data["status"], "completed");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn message_lifetime_and_outbox_do_not_double_emit_or_regress_recipient_terminal_state() {
        let (hub, dir, bot) = test_hub_with_bot();
        let id = "req-recipient-idem";
        let back = Return {
            network: "home".into(),
            to: "asker@laptop".parse().unwrap(),
            request: id.into(),
            from: bot.id.clone(),
            ack: true,
        };
        let mut lifetime = MessageLifetime::new(&hub, id, "do work", Back::Remote(back.clone()), &bot.name, 1);
        let notice = Exchange {
            request: id,
            source: "asker@laptop",
            target: &bot.id,
            text: "do work",
            peer_name: Some("Asker on laptop"),
            hops: None,
        }
        .notice(&hub, &bot.id, "Message from Asker on laptop: do work", true)
        .unwrap();
        lifetime.direct_entries.push(notice.clone());
        lifetime.start();
        lifetime.end(&End::Replied { text: "all done", shown: false }, "reply");
        // A second end() or Drop (simulating idle stop after completion) must not overwrite Completed or record Cancelled.
        lifetime.end(&End::Cancelled(STOPPED), "cancelled");
        drop(lifetime);

        assert_eq!(hub.store.entry(&notice).unwrap().data["status"], "completed");
        let row = load_outbox(&hub.store, id).unwrap();
        assert_eq!(row.outcome, RequestStatus::Completed);
        assert!(!record_reply(&hub.store, &back, STOPPED, RequestStatus::Cancelled, 1).unwrap());
        assert_eq!(load_outbox(&hub.store, id).unwrap().outcome, RequestStatus::Completed);

        let _ = std::fs::remove_dir_all(dir);
    }

    async fn paired_remote_hosts() -> (
        std::path::PathBuf,
        Arc<Hub>,
        Arc<Hub>,
        mpsc::UnboundedReceiver<Cmd>,
        mpsc::UnboundedReceiver<Cmd>,
        crate::network::Slot,
        crate::network::Slot,
    ) {
        let root = std::env::temp_dir().join(format!("codync-w6-2b-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("desk")).unwrap();
        std::fs::create_dir_all(root.join("laptop")).unwrap();

        let desk_store = Store::open(&root.join("desk/codync.db")).unwrap();
        let mut reviewer = bot("reviewer", "Reviewer", "/tmp");
        reviewer.max_threads = Some(1);
        desk_store.save_bot(&reviewer).unwrap();
        let desk_id = crate::remote::identity::Identity::load_or_create(&root.join("desk")).unwrap();
        let desk_hub = Hub::new(desk_store, "desk-host".into(), desk_id, "tok-d".into(), 0);

        let laptop_store = Store::open(&root.join("laptop/codync.db")).unwrap();
        let mika = bot("mika", "Mika", "/tmp");
        let other = bot("other", "Other", "/tmp");
        laptop_store.save_bot(&mika).unwrap();
        laptop_store.save_bot(&other).unwrap();
        let laptop_id = crate::remote::identity::Identity::load_or_create(&root.join("laptop")).unwrap();
        let laptop_hub = Hub::new(laptop_store, "laptop-host".into(), laptop_id, "tok-l".into(), 0);

        let (desk_node, desk_inbox) =
            Node::start(&root.join("desk/net"), &codync_network::Connector::Private).await.unwrap();
        desk_node.create("desk").unwrap();
        let invite = desk_node.invite().unwrap();

        let (laptop_node, laptop_inbox) =
            Node::start(&root.join("laptop/net"), &codync_network::Connector::Private).await.unwrap();
        laptop_node.join(&invite, "laptop").await.unwrap();

        let desk_slot = crate::network::attach_test_node(&desk_hub, "home", "home", desk_node);
        let laptop_slot = crate::network::attach_test_node(&laptop_hub, "home", "home", laptop_node);

        let reviewer_rx = desk_hub.attach_bot_for_test("reviewer");
        let mika_rx = laptop_hub.attach_bot_for_test("mika");
        laptop_hub.team.start_turn("mika", crate::chat::team::Turn::Chat(0));
        hold_remote_requests(&desk_hub);
        tokio::spawn(listen(desk_hub.clone(), "home".into(), desk_inbox));
        tokio::spawn(listen(laptop_hub.clone(), "home".into(), laptop_inbox));

        (root, laptop_hub, desk_hub, mika_rx, reviewer_rx, laptop_slot, desk_slot)
    }

    /// These tests drive the recipient themselves. Reserve its conversation's
    /// coordinator before delivery, so it cannot consume/end the request first.
    fn hold_remote_requests(hub: &Arc<Hub>) {
        let reviewer = hub.store.bot("reviewer").unwrap().unwrap().config;
        let conversation = super::super::conversation::between(
            hub,
            &reviewer,
            Side::Peer { id: "mika@laptop", name: "Mika on laptop" },
        )
        .unwrap();
        hub.groups.hold_for_test(&Lane::main(&conversation.id));
    }

    async fn take_team_request(
        hub: &Hub,
        id: &str,
        bot_rx: &mut mpsc::UnboundedReceiver<Cmd>,
    ) -> crate::chat::team::BotRequest {
        let req = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(r) = hub.team.take(id) {
                    return r;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("reviewer receives BotRequest");
        while let Ok(cmd) = bot_rx.try_recv() {
            assert!(matches!(cmd, Cmd::DreamRecount), "expected only Cmd::DreamRecount");
        }
        req
    }

    #[tokio::test]
    async fn cancel_after_completed_is_ignored_and_terminal_state_wins() {
        let (root, laptop_hub, desk_hub, mut mika_rx, mut reviewer_rx, laptop_slot, desk_slot) =
            Box::pin(paired_remote_hosts()).await;
        let mika = laptop_hub.store.bot("mika").unwrap().unwrap().config;
        let to = match laptop_hub.network.recipient("reviewer@desk").unwrap() {
            crate::network::Recipient::There(t) => t,
            crate::network::Recipient::Here(_) => panic!("expected remote target"),
        };

        let sent = message(&laptop_hub, &mika, "mika", &to, "review patch").await.unwrap();
        let req_id = sent["requestId"].as_str().unwrap().to_owned();

        // Recipient receives the request and completes it normally.
        let req = take_team_request(&desk_hub, &req_id, &mut reviewer_rx).await;
        req.complete("LGTM", false, codync_network::Access::Allow);

        // Sender settles to Completed.
        let reply = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Cmd::BotReply(r) = mika_rx.recv().await.expect("mika cmd") {
                    return r;
                }
            }
        })
        .await
        .expect("mika receives Completed BotReply");
        assert_eq!(reply.request_id, req_id);
        assert_eq!(reply.outcome.as_deref(), Ok("LGTM"));
        assert_eq!(load_request(&laptop_hub.store, &req_id).unwrap().outcome, RequestStatus::Completed);

        // Sender-side cancel on an already-Completed request is smoothly ignored with 0 outbound letters.
        let cancel_res = cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("mika"), &req_id).await.unwrap();
        assert_eq!(cancel_res["ignored"], true);
        assert_eq!(cancel_res["status"], "completed");
        let user_cancel = cancel_request(&laptop_hub, CancelCaller::LocalUser, None, &req_id).await.unwrap();
        assert_eq!(user_cancel["ignored"], true);
        assert_eq!(load_request(&laptop_hub.store, &req_id).unwrap().outcome, RequestStatus::Completed);

        // Recipient-side cancel arriving late after Completed must also be ignored with 0 stops & unchanged outbox.
        let late_cancel = Message {
            id: "late-cancel-letter".into(),
            from: "mika@laptop".parse().unwrap(),
            to: "reviewer".into(),
            body: "[cancel]".into(),
            wake: false,
            reply_to: Some(req_id.clone()),
            hops: 0,
            meta: Some(json!({"codync": {"action": "cancel", "requestId": req_id}})),
            access: codync_network::Access::Allow,
        };
        take(&desk_hub, "home", &late_cancel).unwrap();
        assert_eq!(load_outbox(&desk_hub.store, &req_id).unwrap().outcome, RequestStatus::Completed);
        assert!(reviewer_rx.try_recv().is_err(), "no extra stop/cancel cmd should reach reviewer");
        assert!(mika_rx.try_recv().is_err(), "no extra reply should reach mika");

        laptop_slot.node.shutdown().await;
        desk_slot.node.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn cancel_while_sent_triggers_local_stop_once_and_returns_single_cancelled_receipt() {
        let (root, laptop_hub, desk_hub, mut mika_rx, mut reviewer_rx, laptop_slot, desk_slot) =
            Box::pin(paired_remote_hosts()).await;
        let mika = laptop_hub.store.bot("mika").unwrap().unwrap().config;
        let to = match laptop_hub.network.recipient("reviewer@desk").unwrap() {
            crate::network::Recipient::There(t) => t,
            crate::network::Recipient::Here(_) => panic!("expected remote target"),
        };

        // Keep reviewer's single thread slot occupied by a mocked working task so `work::add_request`
        // queues `req` without spawning an external agent process.
        crate::chat::work::put_working_for_test(&desk_hub.store, "reviewer", "thread-busy");
        let _busy_rx = desk_hub.attach_bot_for_test("thread-busy");

        let sent = message(&laptop_hub, &mika, "mika", &to, "long running analysis").await.unwrap();
        let req_id = sent["requestId"].as_str().unwrap().to_owned();
        assert_eq!(load_request(&laptop_hub.store, &req_id).unwrap().outcome, RequestStatus::Sent);

        let req = take_team_request(&desk_hub, &req_id, &mut reviewer_rx).await;
        crate::chat::work::add_request(&desk_hub, "reviewer", req);

        // Transition the boxed request task into Working on a mock thread actor so we can observe
        // that `work::steer::stop` dispatches `Cmd::Stop` exactly once.
        let mut thread_rx = desk_hub.attach_bot_for_test("thread-req");
        let tasks_raw = desk_hub.store.kv_get("work.reviewer").unwrap();
        let mut tasks: Value = serde_json::from_str(&tasks_raw).unwrap();
        let req_task = tasks
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|t| t["id"].as_str() != Some("i1"))
            .expect("boxed BotRequest task");
        req_task["status"] = json!("working");
        req_task["thread"] = json!("thread-req");
        desk_hub.store.kv_set("work.reviewer", &tasks.to_string()).unwrap();

        // Dispatch cancel from the original requester.
        let c1 = cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("mika"), &req_id).await.unwrap();
        assert_eq!(c1["status"], "cancelling");

        // Local stop path (`Cmd::Stop`) fires on the working thread exactly once.
        let first_cmd = tokio::time::timeout(Duration::from_secs(5), thread_rx.recv())
            .await
            .expect("thread-req receives Cmd::Stop")
            .expect("channel open");
        assert!(matches!(first_cmd, Cmd::Stop), "expected Cmd::Stop");

        // Sender receives exactly ONE Cancelled BotReply and settles notice/ledger to Cancelled.
        let reply = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Cmd::BotReply(r) = mika_rx.recv().await.expect("mika cmd") {
                    return r;
                }
            }
        })
        .await
        .expect("mika receives Cancelled BotReply");
        assert_eq!(reply.request_id, req_id);
        assert!(reply.outcome.is_err(), "cancelled request must yield error BotReply");
        assert_eq!(load_request(&laptop_hub.store, &req_id).unwrap().outcome, RequestStatus::Cancelled);
        assert_eq!(load_outbox(&desk_hub.store, &req_id).unwrap().outcome, RequestStatus::Cancelled);

        // `work::ended` emits `Cmd::TaskOver` alongside the initial `Cmd::Stop`; ensure no second `Cmd::Stop` fired.
        while let Ok(cmd) = thread_rx.try_recv() {
            assert!(matches!(cmd, Cmd::TaskOver), "unexpected extra command on thread-req after first stop");
        }

        // Calling cancel again after terminal Cancelled receipt is ignored and emits 0 extra stops or replies.
        let after = cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("mika"), &req_id).await.unwrap();
        assert_eq!(after["ignored"], true);
        assert_eq!(after["status"], "cancelled");
        assert!(thread_rx.try_recv().is_err(), "post-terminal cancel must not trigger a second Cmd::Stop");
        assert!(mika_rx.try_recv().is_err(), "post-terminal cancel must not emit a second BotReply");

        laptop_slot.node.shutdown().await;
        desk_slot.node.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn unauthorized_cancel_is_rejected_before_any_outbound_letter() {
        let (root, laptop_hub, desk_hub, _mika_rx, mut reviewer_rx, laptop_slot, desk_slot) =
            Box::pin(paired_remote_hosts()).await;
        let mika = laptop_hub.store.bot("mika").unwrap().unwrap().config;
        let to = match laptop_hub.network.recipient("reviewer@desk").unwrap() {
            crate::network::Recipient::There(t) => t,
            crate::network::Recipient::Here(_) => panic!("expected remote target"),
        };

        let sent = message(&laptop_hub, &mika, "mika", &to, "owned by mika").await.unwrap();
        let req_id = sent["requestId"].as_str().unwrap().to_owned();

        // Take and hold the initial BotRequest on desk so we can prove 0 further commands reach desk.
        let _req = take_team_request(&desk_hub, &req_id, &mut reviewer_rx).await;

        // All unauthorized callers on sender host must fail BEFORE sending any outbound letter.
        assert!(cancel_request(&laptop_hub, CancelCaller::Bot("other"), Some("other"), &req_id).await.is_err());
        assert!(cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("other"), &req_id).await.is_err());
        assert!(cancel_request(&laptop_hub, CancelCaller::Asker("other"), Some("other"), &req_id).await.is_err());
        assert!(cancel_request(&laptop_hub, CancelCaller::LocalUser, Some("other"), &req_id).await.is_err());
        assert!(cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("mika"), "unknown-req").await.is_err());

        // Recipient-side validation must also reject forged peer/network/target mismatches.
        let mut wrong_sender = Message {
            id: "forged-sender".into(),
            from: "other@laptop".parse().unwrap(),
            to: "reviewer".into(),
            body: "[cancel]".into(),
            wake: false,
            reply_to: Some(req_id.clone()),
            hops: 0,
            meta: Some(json!({"codync": {"action": "cancel", "requestId": req_id}})),
            access: codync_network::Access::Allow,
        };
        assert!(take(&desk_hub, "home", &wrong_sender).is_err());
        wrong_sender.id = "forged-net".into();
        wrong_sender.from = "mika@laptop".parse().unwrap();
        assert!(take(&desk_hub, "other-network", &wrong_sender).is_err());
        wrong_sender.id = "forged-target".into();
        wrong_sender.to = "some-other-bot".into();
        assert!(take(&desk_hub, "home", &wrong_sender).is_err());

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(reviewer_rx.try_recv().is_err(), "no outbound cancel letter or stop cmd should arrive on desk");
        assert!(load_outbox(&desk_hub.store, &req_id).is_none(), "request remains uncancelled on desk");
        assert_eq!(load_request(&laptop_hub.store, &req_id).unwrap().outcome, RequestStatus::Sent);

        laptop_slot.node.shutdown().await;
        desk_slot.node.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn sender_repeat_cancel_while_in_flight_is_idempotent_without_resending() {
        let root = std::env::temp_dir().join(format!("codync-w6-2b-idem-send-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("desk")).unwrap();
        std::fs::create_dir_all(root.join("laptop")).unwrap();

        let desk_store = Store::open(&root.join("desk/codync.db")).unwrap();
        let reviewer = bot("reviewer", "Reviewer", "/tmp");
        desk_store.save_bot(&reviewer).unwrap();
        let desk_id = crate::remote::identity::Identity::load_or_create(&root.join("desk")).unwrap();
        let desk_hub = Hub::new(desk_store, "desk-host".into(), desk_id, "tok-d".into(), 0);

        let laptop_store = Store::open(&root.join("laptop/codync.db")).unwrap();
        let mika = bot("mika", "Mika", "/tmp");
        laptop_store.save_bot(&mika).unwrap();
        let laptop_id = crate::remote::identity::Identity::load_or_create(&root.join("laptop")).unwrap();
        let laptop_hub = Hub::new(laptop_store, "laptop-host".into(), laptop_id, "tok-l".into(), 0);

        let (desk_node, mut desk_inbox) =
            Node::start(&root.join("desk/net"), &codync_network::Connector::Private).await.unwrap();
        desk_node.create("desk").unwrap();
        let invite = desk_node.invite().unwrap();

        let (laptop_node, laptop_inbox) =
            Node::start(&root.join("laptop/net"), &codync_network::Connector::Private).await.unwrap();
        laptop_node.join(&invite, "laptop").await.unwrap();

        let desk_slot = crate::network::attach_test_node(&desk_hub, "home", "home", desk_node);
        let laptop_slot = crate::network::attach_test_node(&laptop_hub, "home", "home", laptop_node);

        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let peers = laptop_slot.node.peers().await.unwrap_or_default();
                if peers.iter().any(|p| p.name == "desk" && p.agents.iter().any(|a| a.id == "reviewer")) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("paired network directory should sync");

        let mut mika_rx = laptop_hub.attach_bot_for_test("mika");
        let mut reviewer_rx = desk_hub.attach_bot_for_test("reviewer");
        laptop_hub.team.start_turn("mika", crate::chat::team::Turn::Chat(0));
        hold_remote_requests(&desk_hub);
        tokio::spawn(listen(laptop_hub.clone(), "home".into(), laptop_inbox));

        let to = match laptop_hub.network.recipient("reviewer@desk").unwrap() {
            crate::network::Recipient::There(t) => t,
            crate::network::Recipient::Here(_) => panic!("expected remote target"),
        };

        // 1. Send initial request; hold desk_inbox manually so no Cancelled receipt returns yet.
        let sent = message(&laptop_hub, &mika, "mika", &to, "in-flight task").await.unwrap();
        let req_id = sent["requestId"].as_str().unwrap().to_owned();
        let req_msg = tokio::time::timeout(Duration::from_secs(5), desk_inbox.recv())
            .await
            .expect("desk receives initial request")
            .expect("inbox open");
        take(&desk_hub, "home", &req_msg).unwrap();
        let req = take_team_request(&desk_hub, &req_id, &mut reviewer_rx).await;

        // 2. First cancel_request while in-flight emits exactly 1 outbound cancel letter.
        let c1 = cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("mika"), &req_id).await.unwrap();
        assert_eq!(c1["status"], "cancelling");
        assert!(c1.get("ignored").is_none());
        let cancel_msg = tokio::time::timeout(Duration::from_secs(5), desk_inbox.recv())
            .await
            .expect("desk receives first cancel letter")
            .expect("inbox open");
        assert!(matches!(parse_codync_meta(cancel_msg.meta.as_ref()), CodyncMeta::Cancel { .. }));

        // 3. Second cancel_request BEFORE any Cancelled receipt returns deterministically returns Ok(ignored: true)
        //    and sends 0 additional outbound letters (no Guard::admit Repeat refusal).
        let c2 = cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("mika"), &req_id).await.unwrap();
        assert_eq!(c2["requestId"], req_id);
        assert_eq!(c2["status"], "cancelling");
        assert_eq!(c2["ignored"], true);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(desk_inbox.try_recv().is_err(), "repeat cancel while in-flight must send 0 extra letters");

        // 4. Verify send failure rolls back Waiter.cancel_requested so caller can retry.
        let retry_id = "req-rollback";
        let retry_entry = seed_remote_request(&laptop_hub, &mika, retry_id);
        assert!(!retry_entry.is_empty());
        laptop_hub.waiting.all.locked().get_mut(retry_id).unwrap().remote_route =
            Some(("missing-network".into(), "mika".into(), "reviewer@desk".parse().unwrap()));
        assert!(cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("mika"), retry_id).await.is_err());
        assert!(
            !laptop_hub.waiting.all.locked().get(retry_id).unwrap().cancel_requested,
            "send failure must roll back cancel_requested"
        );

        // Drain desk cancel_msg -> reviewer completes/cancels -> laptop settles once.
        take(&desk_hub, "home", &cancel_msg).unwrap();
        let cancel_cmd = tokio::time::timeout(Duration::from_secs(5), reviewer_rx.recv())
            .await
            .expect("reviewer receives Cmd::CancelRequest")
            .expect("channel open");
        assert!(matches!(cancel_cmd, Cmd::CancelRequest { request_id } if request_id == req_id));
        req.cancel();
        let reply = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Cmd::BotReply(r) = mika_rx.recv().await.expect("mika cmd") {
                    return r;
                }
            }
        })
        .await
        .expect("mika receives Cancelled BotReply");
        assert_eq!(reply.request_id, req_id);
        assert!(reply.outcome.is_err());

        laptop_slot.node.shutdown().await;
        desk_slot.node.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn recipient_duplicate_cancel_while_inbound_hits_duplicate_and_stops_once() {
        let (root, laptop_hub, desk_hub, mut mika_rx, mut reviewer_rx, laptop_slot, desk_slot) =
            Box::pin(paired_remote_hosts()).await;
        let req_id = "req-inbound-dup";

        // Deliver the initial remote request directly via take() so it sits in `hub.waiting.inbound`.
        let initial_msg = Message {
            id: req_id.into(),
            from: "mika@laptop".parse().unwrap(),
            to: "reviewer".into(),
            body: "do slow work".into(),
            wake: true,
            reply_to: None,
            hops: 1,
            meta: Some(json!({"codync": {"ack": 1}})),
            access: codync_network::Access::Allow,
        };
        take(&desk_hub, "home", &initial_msg).unwrap();
        assert!(desk_hub.waiting.inbound.locked().contains_key(req_id));

        let req = take_team_request(&desk_hub, req_id, &mut reviewer_rx).await;

        // First valid cancel letter (m.id = "cancel-1") hits InboundCancel::Stop and queues 1 Cmd::CancelRequest.
        let cancel_1 = Message {
            id: "cancel-1".into(),
            from: "mika@laptop".parse().unwrap(),
            to: "reviewer".into(),
            body: "[cancel]".into(),
            wake: false,
            reply_to: Some(req_id.into()),
            hops: 0,
            meta: Some(json!({"codync": {"action": "cancel", "requestId": req_id}})),
            access: codync_network::Access::Allow,
        };
        take(&desk_hub, "home", &cancel_1).unwrap();

        // Second valid cancel letter with a different m.id ("cancel-2") while request_id is STILL in `inbound`
        // deterministically hits `InboundCancel::Duplicate` and triggers 0 additional local stops.
        assert!(desk_hub.waiting.inbound.locked().contains_key(req_id));
        assert!(matches!(
            desk_hub.waiting.claim_inbound_cancel("home", &"mika@laptop".parse().unwrap(), Some("reviewer"), req_id),
            Ok(InboundCancel::Duplicate)
        ));
        let cancel_2 = Message { id: "cancel-2".into(), ..cancel_1 };
        take(&desk_hub, "home", &cancel_2).unwrap();

        // Only ONE Cmd::CancelRequest was sent to reviewer.
        let cmd = reviewer_rx.try_recv().expect("exactly one Cmd::CancelRequest");
        assert!(matches!(cmd, Cmd::CancelRequest { request_id } if request_id == req_id));
        assert!(reviewer_rx.try_recv().is_err(), "duplicate cancel must not trigger a second Cmd::CancelRequest");

        // Seed sender waiter on laptop_hub and settle the single local request -> exactly 1 Cancelled receipt.
        let _entry = seed_remote_request(&laptop_hub, &laptop_hub.store.bot("mika").unwrap().unwrap().config, req_id);
        req.cancel();
        assert!(!desk_hub.waiting.inbound.locked().contains_key(req_id));
        assert_eq!(load_outbox(&desk_hub.store, req_id).unwrap().outcome, RequestStatus::Cancelled);

        let reply = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Cmd::BotReply(r) = mika_rx.recv().await.expect("mika cmd") {
                    return r;
                }
            }
        })
        .await
        .expect("mika receives single Cancelled BotReply");
        assert_eq!(reply.request_id, req_id);
        assert!(reply.outcome.is_err());
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(mika_rx.try_recv().is_err(), "must emit exactly one Cancelled BotReply");

        laptop_slot.node.shutdown().await;
        desk_slot.node.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn queued_request_persists_pending_and_pump_delivers_with_same_letter_id() {
        let (hub, dir, bot) = test_hub_with_bot();
        let net_dir = dir.join("net");
        let (desk, _) = Node::start(&net_dir.join("desk"), &codync_network::Connector::Private).await.unwrap();
        desk.create("desk").unwrap();
        let (laptop, laptop_inbox) =
            Node::start(&net_dir.join("laptop"), &codync_network::Connector::Private).await.unwrap();
        let reviewer = codync_network::Agent {
            id: "reviewer".into(),
            name: "Reviewer".into(),
            about: String::new(),
            kind: AgentKind::Codync,
        };
        laptop.set_agents([(reviewer, codync_network::Reach::App)]);
        laptop.join(&desk.invite().unwrap(), "laptop").await.unwrap();
        let _ = desk.peers().await.unwrap();

        let _slot = crate::network::attach_test_node(&hub, "home", "home", desk);
        hub.team.start_turn(&bot.id, crate::chat::team::Turn::Chat(0));

        // 1. Offline send returns Sent::Queued -> must stay OutboxStatus::Pending (never Sent).
        laptop.shutdown().await;
        let to = Target { network: "home".into(), address: "reviewer@laptop".parse().unwrap() };
        let res = message(&hub, &bot, &bot.id, &to, "offline prompt").await.unwrap();
        let queued_id = res["requestId"].as_str().unwrap().to_owned();
        let row = load_request(&hub.store, &queued_id).unwrap();
        assert_eq!(row.outcome, RequestStatus::Queued);
        assert_eq!(row.status, OutboxStatus::Pending);

        let letter = request_letter_for(&row);
        assert_eq!(letter.id, queued_id);
        assert_eq!(letter.reply_to, None);
        assert_eq!(letter.meta, None);

        // Failed / Dead / already-Sent rows must never be claimed by pump().
        let mut dead_letter = Letter::new("mika", "reviewer@laptop".parse().unwrap(), "dead").hops(1);
        dead_letter.id = "req-dead".into();
        record_request(&hub.store, "home", &dead_letter).unwrap();
        update_request(&hub.store, "req-dead", RequestStatus::Failed, OutboxStatus::Dead);
        assert!(claim_request(&hub.store, "req-dead").is_none());

        let mut sent_letter = Letter::new("mika", "reviewer@laptop".parse().unwrap(), "sent").hops(1);
        sent_letter.id = "req-already-sent".into();
        record_request(&hub.store, "home", &sent_letter).unwrap();
        update_request(&hub.store, "req-already-sent", RequestStatus::Sent, OutboxStatus::Sent);
        assert!(claim_request(&hub.store, "req-already-sent").is_none());

        // 2. Restart peer (new live laptop2 on its own slot) and verify pump() delivers a Pending/Queued row.
        let (hub2, dir2, bot2) = test_hub_with_bot();
        let net2 = dir2.join("net");
        let (desk2, _) = Node::start(&net2.join("desk"), &codync_network::Connector::Private).await.unwrap();
        desk2.create("desk").unwrap();
        let (laptop2, mut inbox2) =
            Node::start(&net2.join("laptop"), &codync_network::Connector::Private).await.unwrap();
        let reviewer2 = codync_network::Agent {
            id: "reviewer".into(),
            name: "Reviewer".into(),
            about: String::new(),
            kind: AgentKind::Codync,
        };
        laptop2.set_agents([(reviewer2, codync_network::Reach::App)]);
        laptop2.join(&desk2.invite().unwrap(), "laptop").await.unwrap();
        let _ = desk2.peers().await.unwrap();
        let slot2 = crate::network::attach_test_node(&hub2, "home", "home", desk2);

        let replay_id = "req-replay-1";
        let mut replay_letter = Letter::new("mika", "reviewer@laptop".parse().unwrap(), "please review").hops(2);
        replay_letter.id = replay_id.into();
        record_request_for(&hub2.store, "home", &replay_letter, Some(&bot2.id), None).unwrap();
        let route = Some(("home".into(), "mika".into(), "reviewer@laptop".parse().unwrap()));
        let asked = Asked {
            source: &bot2,
            id: replay_id,
            address: "reviewer@laptop",
            peer: "Reviewer on laptop",
            body: "please review",
            origin: None,
            asker: None,
        };
        let entry_id = open_request_in_conversation(&hub2, asked, None, route, None, None, 2).unwrap();
        save_remote_waiter(
            &hub2.store,
            replay_id,
            &RemoteWaiter {
                sender_bot_id: bot2.id.clone(),
                entry_id: entry_id.clone(),
                peer: "Reviewer on laptop".into(),
                quote: "please review".into(),
                hops: 2,
                created_at: now_ms(),
                until: None,
            },
        )
        .unwrap();

        pump(&hub2).await;

        let delivered = tokio::time::timeout(Duration::from_secs(5), inbox2.recv()).await.unwrap().unwrap();
        assert_eq!(delivered.id, replay_id);
        assert_eq!(delivered.reply_to, None);
        assert_eq!(delivered.meta, None);
        assert_eq!(delivered.hops, 2);

        let after = load_request(&hub2.store, replay_id).unwrap();
        assert_eq!(after.outcome, RequestStatus::Sent);
        assert_eq!(after.status, OutboxStatus::Sent);
        assert_eq!(hub2.store.entry(&entry_id).unwrap().data["status"], "sent");

        // Cleanup
        drop(laptop_inbox);
        for slot in hub.network.slots() {
            slot.node.shutdown().await;
        }
        slot2.node.shutdown().await;
        laptop2.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }

    #[tokio::test]
    async fn parked_remote_request_emits_monotonic_heartbeats_and_cascades_cancel_to_children() {
        let (root, laptop_hub, desk_hub, mut mika_rx, mut reviewer_rx, laptop_slot, desk_slot) =
            Box::pin(paired_remote_hosts()).await;
        desk_hub.work.request_wait.set_heartbeat_interval_for_test(Duration::from_millis(60));
        let mika = laptop_hub.store.bot("mika").unwrap().unwrap().config;
        let to = match laptop_hub.network.recipient("reviewer@desk").unwrap() {
            crate::network::Recipient::There(t) => t,
            crate::network::Recipient::Here(_) => panic!("expected remote target"),
        };

        let sent = message(&laptop_hub, &mika, "mika", &to, "derive subtasks").await.unwrap();
        let req_id = sent["requestId"].as_str().unwrap().to_owned();

        let mut req = take_team_request(&desk_hub, &req_id, &mut reviewer_rx).await;
        req.mark_started();

        // Register derived child task in desk_hub and park the remote request.
        crate::chat::work::request_wait::begin_turn(
            &desk_hub,
            "thread-rev",
            "reviewer",
            &req_id,
            codync_network::Access::Allow,
        );
        crate::chat::work::request_wait::insert_test_derived_child(
            &desk_hub,
            "reviewer",
            "remote-child-1",
            "Subtask A",
            &req_id,
        );
        assert!(crate::chat::work::request_wait::record_child_for_request(
            &desk_hub,
            "thread-rev",
            &req_id,
            "remote-child-1",
            "Subtask A",
        ));
        crate::chat::work::request_wait::finish_or_park(
            &desk_hub,
            "thread-rev",
            None,
            req,
            Ok("Delegated".into()),
            false,
        );

        // W6-2A: sender side must observe periodic monotonic heartbeats (seq >= 4) while parked.
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let history = laptop_hub.store.history("mika", i64::MAX, 50).unwrap();
                let seq = history
                    .iter()
                    .find(|e| e.data["delegationId"] == req_id.as_str())
                    .and_then(|e| e.data["botMessage"]["stageSeq"].as_u64())
                    .unwrap_or(0);
                if seq >= 4 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("sender must receive monotonic W6-2A heartbeats past seq 3 while waiting on subtasks");

        // W6-2B: sender cancels the parked remote request -> cascade stops child task on desk and returns Cancelled.
        let cancel_res = cancel_request(&laptop_hub, CancelCaller::Bot("mika"), Some("mika"), &req_id).await.unwrap();
        assert_eq!(cancel_res["status"], "cancelling");

        let reply = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Cmd::BotReply(r) = mika_rx.recv().await.expect("mika cmd") {
                    return r;
                }
            }
        })
        .await
        .expect("mika receives Cancelled BotReply");
        assert_eq!(reply.request_id, req_id);
        assert!(reply.outcome.is_err());
        assert_eq!(load_request(&laptop_hub.store, &req_id).unwrap().outcome, RequestStatus::Cancelled);
        assert_eq!(load_outbox(&desk_hub.store, &req_id).unwrap().outcome, RequestStatus::Cancelled);

        assert_eq!(
            crate::chat::work::request_wait::task_status_for_test(&desk_hub, "reviewer", "remote-child-1"),
            Some(crate::chat::work::Status::Stopped),
            "remote cancel must cascade-stop derived child"
        );

        laptop_slot.node.shutdown().await;
        desk_slot.node.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn inbound_remote_rejects_multi_network_alias_cycle_and_preserves_a_b_c_chain_order() {
        let dir = std::env::temp_dir().join(format!("codync-h2-multi-net-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("codync.db")).unwrap();
        let alpha = bot("alpha", "alpha", "/tmp");
        let bot_b = bot("bot-b", "b", "/tmp");
        store.save_bot(&alpha).unwrap();
        store.save_bot(&bot_b).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "test".into(), identity, "tok".into(), 0);

        let (node1, _inbox1) = Node::start(&dir.join("net1"), &codync_network::Connector::Private).await.unwrap();
        node1.create("lap").unwrap();
        let (node2, _inbox2) = Node::start(&dir.join("net2"), &codync_network::Connector::Private).await.unwrap();
        node2.create("macbook").unwrap();

        let slot1 = crate::network::attach_test_node(&hub, "net1", "net1", node1);
        let slot2 = crate::network::attach_test_node(&hub, "net2", "net2", node2);
        let mut alpha_rx = hub.attach_bot_for_test("alpha");

        let aliases = crate::chat::team::local_bot_aliases(&hub, "alpha");
        assert!(aliases.iter().any(|a| a == "alpha@lap"), "{aliases:?}");
        assert!(aliases.iter().any(|a| a == "alpha@macbook"), "{aliases:?}");

        // Inbound relay with alpha@lap already in chain arriving on net2 (alpha@macbook) must be blocked as a cycle.
        let alias_cycle = super::super::relay::RelayContext {
            root_request_id: "root-alias-1".into(),
            parent_request_id: "parent-alias-1".into(),
            call_chain: vec!["alpha@lap".into(), "beta@desk".into(), "alpha@macbook".into()],
            depth: 2,
            max_depth: 4,
            access: codync_network::Access::Allow,
        };
        let inbound_msg = Message {
            id: "msg-alias-cycle".into(),
            from: "beta@desk".parse().unwrap(),
            to: "alpha".into(),
            body: "loop back".into(),
            wake: true,
            reply_to: None,
            hops: 2,
            meta: Some(json!({"codync": {"ack": 1, "relay": alias_cycle}})),
            access: codync_network::Access::Allow,
        };
        let err = take(&hub, "net2", &inbound_msg).expect_err("multi-network alias cycle must fail");
        assert!(err.to_string().contains("relay cycle detected"), "{err}");
        assert!(already_seen(&hub.store, "msg-alias-cycle"), "rejected inbound letter must be marked seen");
        assert_eq!(load_outbox(&hub.store, "msg-alias-cycle").unwrap().outcome, RequestStatus::Failed);
        assert!(alpha_rx.try_recv().is_err(), "cycle must not deliver Cmd::BotRequest");

        // Local A -> Local B -> Remote C aligns B to b@lap and preserves exact order ["a", "b@lap", "c@desk"].
        let local_ab =
            super::super::relay::RelayContext::root("req-root-abc", "a", "bot-b", 3, codync_network::Access::Allow, 50)
                .unwrap();
        let aligned = align_outbound_relay(&hub, "bot-b", "b@lap", local_ab);
        let outbound_bc =
            aligned.advance_for_request("req-parent-b", "c@desk", codync_network::Access::Allow, 50, None).unwrap();
        assert_eq!(outbound_bc.call_chain, ["a", "b@lap", "c@desk"]);
        let validated_on_c = super::super::relay::validate_inbound_remote(
            outbound_bc,
            "b@lap",
            "uuid-c",
            &["c@desk".into()],
            codync_network::Access::Allow,
            50,
        )
        .unwrap();
        assert_eq!(validated_on_c.call_chain, ["a", "b@lap", "c@desk"]);

        slot1.node.shutdown().await;
        slot2.node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn remote_relay_parent_cancel_before_send_aborts_without_orphan() {
        let dir = std::env::temp_dir().join(format!("codync-h3-remote-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("laptop.db")).unwrap();
        let mika = bot("mika", "Mika", "/tmp");
        store.save_bot(&mika).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "laptop".into(), identity, "tok".into(), 0);

        let (desk_node, mut desk_inbox) =
            Node::start(&dir.join("desk-net"), &codync_network::Connector::Private).await.unwrap();
        desk_node.create("desk").unwrap();
        let reviewer = codync_network::Agent {
            id: "reviewer".into(),
            name: "Reviewer".into(),
            about: String::new(),
            kind: AgentKind::Codync,
        };
        desk_node.set_agents([(reviewer, codync_network::Reach::App)]);
        let invite = desk_node.invite().unwrap();
        let (laptop_node, _laptop_inbox) =
            Node::start(&dir.join("laptop-net"), &codync_network::Connector::Private).await.unwrap();
        laptop_node.join(&invite, "laptop").await.unwrap();
        let slot = crate::network::attach_test_node(&hub, "home", "home", laptop_node);

        let to = Target { network: "home".into(), address: "reviewer@desk".parse().unwrap() };
        let parent_relay = super::super::relay::RelayContext::root(
            "req-parent-h3",
            "asker",
            "mika",
            3,
            codync_network::Access::Allow,
            50,
        )
        .unwrap();
        let child_relay = parent_relay
            .advance_for_request("req-parent-h3", "reviewer@desk", codync_network::Access::Allow, 50, None)
            .unwrap();

        // Pre-send parent cancel: open_request + wait_until + record_child_relay reject before node.send().
        hub.team.start_turn("mika", crate::chat::team::Turn::Request);
        hub.team.set_active_relay("mika", "req-parent-h3", 0, parent_relay);
        crate::chat::work::request_wait::begin_turn(
            &hub,
            "mika",
            "mika",
            "req-parent-h3",
            codync_network::Access::Allow,
        );
        crate::chat::work::request_wait::cancel_request(&hub, "req-parent-h3");

        let letter = Letter::new("mika", to.address.clone(), "should not send")
            .hops(2)
            .meta(json!({"codync": {"ack": 1, "relay": &child_relay}}));
        let letter_id = letter.id.clone();
        let err = send_with_relay(
            &hub,
            &slot.node,
            &mika,
            &to,
            letter,
            Some(&child_relay),
            Some(("mika", "req-parent-h3")),
            Asking { turn: "mika", origin: None, asker: None },
        )
        .await
        .expect_err("cancelled parent must abort send_with_relay before sending letter");
        assert!(err.to_string().contains("already ended or was cancelled"), "{err}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(desk_inbox.try_recv().is_err(), "no letter may be transmitted to desk");
        let row = load_request(&hub.store, &letter_id).unwrap();
        assert_eq!(row.outcome, RequestStatus::Cancelled);
        assert_eq!(row.status, OutboxStatus::Dead);
        assert!(hub.waiting.all.locked().is_empty());
        assert!(matches!(
            hub.team.relay_tracker().lookup_for_cancel(&letter_id),
            super::super::relay::LocalCancelLookup::NotFound
        ));

        // After open_request + register_request, prepare_cancel finds the remote waiter (never returns Ok(None)).
        let req_registered = "req-h3-registered";
        let _entry = seed_remote_request(&hub, &mika, req_registered);
        hub.team.relay_tracker().register_request(
            req_registered,
            "mika",
            super::super::relay::TrackedTarget::Remote { sender_bot_id: "mika".into() },
            None,
        );
        let plan = prepare_cancel(&hub, CancelCaller::Bot("mika"), Some("mika"), req_registered)
            .expect("prepare_cancel succeeds");
        assert!(matches!(plan, Some(CancelPlan::Send { .. })), "remote request must yield CancelPlan::Send");

        slot.node.shutdown().await;
        desk_node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn child_relay_remote_waiter_cleanup_and_restart_settlement() {
        let dir = std::env::temp_dir().join(format!("codync-m1-remote-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("codync.db")).unwrap();
        let mika = bot("mika", "Mika", "/tmp");
        store.save_bot(&mika).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "laptop".into(), identity, "tok".into(), 0);

        // Subcase A: legacy upgrade with depth=2 RemoteWaiter settles notice to Failed + INTERRUPTED and deletes KV.
        let legacy_id = "req-m1-legacy";
        let depth2_ctx = super::super::relay::RelayContext {
            root_request_id: "root-m1".into(),
            parent_request_id: "parent-m1".into(),
            call_chain: vec!["a".into(), "mika@laptop".into(), "reviewer@desk".into()],
            depth: 2,
            max_depth: 4,
            access: codync_network::Access::Allow,
        };
        let mut legacy_letter = Letter::new("mika", "reviewer@desk".parse().unwrap(), "subtask").hops(2);
        legacy_letter.id = legacy_id.into();
        record_request_for(&hub.store, "home", &legacy_letter, Some("mika"), Some(&depth2_ctx)).unwrap();
        let legacy_notice = hub
            .store
            .insert_entry(
                &Lane::main("mika"),
                EntryKind::Notice,
                1,
                &json!({
                    "heading": "Messaged Reviewer",
                    "delegationId": legacy_id,
                    "status": "sent",
                    "relayDepth": 2,
                    "relayParentRequestId": "parent-m1",
                    "botMessage": {
                        "sourceBotId": "mika",
                        "targetBotId": "reviewer@desk",
                        "peerName": "Reviewer on desk",
                        "text": "subtask"
                    }
                }),
            )
            .unwrap();
        save_remote_waiter(
            &hub.store,
            legacy_id,
            &RemoteWaiter {
                sender_bot_id: "mika".into(),
                entry_id: legacy_notice.id.clone(),
                peer: "Reviewer on desk".into(),
                quote: "subtask".into(),
                hops: 2,
                created_at: now_ms(),
                until: None,
            },
        )
        .unwrap();
        let _ = hub.store.expire_pending().unwrap();
        assert_eq!(
            hub.store.entry(&legacy_notice.id).unwrap().data["status"],
            "sent",
            "legacy KV still shields before restore"
        );
        restore_remote_waiters(&hub);
        assert!(load_remote_waiter(&hub.store, legacy_id).is_none(), "legacy child-relay waiter KV deleted");
        assert!(hub.waiting.take_for(legacy_id, None).is_none(), "child relay waiter not restored in memory");
        let after_row = load_request(&hub.store, legacy_id).unwrap();
        assert_eq!(after_row.outcome, RequestStatus::Failed);
        assert_eq!(after_row.status, OutboxStatus::Dead);
        let after_notice = hub.store.entry(&legacy_notice.id).unwrap();
        assert_eq!(after_notice.data["status"], "failed");
        assert!(after_notice.data["text"].as_str().unwrap().contains(crate::store::INTERRUPTED));
        assert_eq!(after_notice.data["botMessage"]["detail"], crate::store::INTERRUPTED);

        // Subcase B: new depth=2 child relay send does NOT persist waiting.remote.<id>, so expire_pending closes it.
        let (desk_node, _desk_inbox) =
            Node::start(&dir.join("desk-net"), &codync_network::Connector::Private).await.unwrap();
        desk_node.create("desk").unwrap();
        let reviewer = codync_network::Agent {
            id: "reviewer".into(),
            name: "Reviewer".into(),
            about: String::new(),
            kind: AgentKind::Codync,
        };
        desk_node.set_agents([(reviewer, codync_network::Reach::App)]);
        let invite = desk_node.invite().unwrap();
        let (laptop_node, _laptop_inbox) =
            Node::start(&dir.join("laptop-net"), &codync_network::Connector::Private).await.unwrap();
        laptop_node.join(&invite, "laptop").await.unwrap();
        let slot = crate::network::attach_test_node(&hub, "home", "home", laptop_node);

        let to = Target { network: "home".into(), address: "reviewer@desk".parse().unwrap() };
        let parent_relay = super::super::relay::RelayContext::root(
            "parent-m1-new",
            "asker",
            "mika@laptop",
            3,
            codync_network::Access::Allow,
            50,
        )
        .unwrap();
        let child_relay = parent_relay
            .advance_for_request("parent-m1-new", "reviewer@desk", codync_network::Access::Allow, 50, None)
            .unwrap();
        hub.team.start_turn("mika", crate::chat::team::Turn::Request);
        hub.team.set_active_relay("mika", "parent-m1-new", 0, parent_relay);
        crate::chat::work::request_wait::begin_turn(
            &hub,
            "mika",
            "mika",
            "parent-m1-new",
            codync_network::Access::Allow,
        );

        let letter = Letter::new("mika", to.address.clone(), "new child relay")
            .hops(2)
            .meta(json!({"codync": {"ack": 1, "relay": &child_relay}}));
        let sent = send_with_relay(
            &hub,
            &slot.node,
            &mika,
            &to,
            letter,
            Some(&child_relay),
            Some(("mika", "parent-m1-new")),
            Asking { turn: "mika", origin: None, asker: None },
        )
        .await
        .unwrap();
        let new_id = sent["requestId"].as_str().unwrap();
        assert!(load_remote_waiter(&hub.store, new_id).is_none(), "depth>1 relay must not persist RemoteWaiter");
        assert_eq!(hub.store.expire_pending().unwrap().closed, 1, "expire_pending must close depth>1 child relay");
        let closed_notice = hub
            .store
            .history("mika", i64::MAX, 50)
            .unwrap()
            .into_iter()
            .find(|e| e.data["delegationId"] == new_id)
            .unwrap();
        assert_eq!(closed_notice.data["status"], "failed");
        assert!(closed_notice.data["text"].as_str().unwrap().contains(crate::store::INTERRUPTED));

        slot.node.shutdown().await;
        desk_node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn remote_root_relay_validation_error_does_not_leak_sender_quota() {
        let dir = std::env::temp_dir().join(format!("codync-m2-remote-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("codync.db")).unwrap();
        let mika = bot("mika", "Mika", "/tmp");
        store.save_bot(&mika).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "laptop".into(), identity, "tok".into(), 0);

        let (laptop_node, _inbox) = Node::start(&dir.join("net"), &codync_network::Connector::Private).await.unwrap();
        laptop_node.create("laptop").unwrap();
        let slot = crate::network::attach_test_node(&hub, "home", "home", laptop_node);
        hub.team.start_turn("mika", crate::chat::team::Turn::Chat(0));

        let to = Target { network: "home".into(), address: "mika@laptop".parse().unwrap() };
        let err = message_with_relay(&hub, &mika, "mika", &to, "self relay", Some(2))
            .await
            .expect_err("self-addressed RelayContext::root must reject before reserving quota");
        assert!(err.to_string().contains("relay cycle detected"), "{err}");
        {
            let state = hub.team.0.locked();
            assert_eq!(state.messages, 0);
            assert!(state.messages_by_sender.is_empty());
        }

        slot.node.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;
    use crate::chat::group::{RemoteGroupKind, RemoteGroupMeta};
    use crate::store::{RemoteWorkspaceAccess, Store};

    #[test]
    fn group_meta_rejects_forged_host_computer_and_invalid_group_id() {
        let valid = json!({
            "kind": "workspaceSync",
            "groupId": "grp-123",
            "groupName": "Crew",
            "hostComputer": "desk",
            "remoteWorkspaceAccess": "readWrite",
            "workspaceBound": true,
            "revoked": false
        });
        let (meta, ws) = parse_and_verify_group_meta(&valid, "group-grp-123", "desk", "home", false).unwrap();
        assert_eq!(meta.group_id, "grp-123");
        assert_eq!(ws.as_ref().map(|w| w.host_computer.as_str()), Some("desk"));
        assert_eq!(ws.as_ref().map(|w| w.access), Some(RemoteWorkspaceAccess::ReadWrite));

        let qualified_ok = json!({
            "kind": "workspaceSync",
            "groupId": "grp-123",
            "groupName": "Crew",
            "hostComputer": "desk.home",
            "remoteWorkspaceAccess": "readOnly",
            "workspaceBound": true
        });
        let (_, ws_multi) = parse_and_verify_group_meta(&qualified_ok, "group-grp-123", "desk", "home", true).unwrap();
        assert_eq!(ws_multi.as_ref().map(|w| w.host_computer.as_str()), Some("desk.home"));

        // Forged sender agent (normal agent or different group sender) -> rejected.
        for bad_sender in ["coder", "owner", "group-other", "GROUP-grp-123", ""] {
            assert!(parse_and_verify_group_meta(&valid, bad_sender, "desk", "home", false).is_err(), "{bad_sender}");
        }

        // Forged hostComputer -> rejected.
        let forged_comp = json!({
            "kind": "workspaceSync",
            "groupId": "grp-123",
            "groupName": "Crew",
            "hostComputer": "other",
            "remoteWorkspaceAccess": "readWrite",
            "workspaceBound": true
        });
        assert!(parse_and_verify_group_meta(&forged_comp, "group-grp-123", "desk", "home", false).is_err());

        // Forged network qualifier -> rejected.
        let forged_net = json!({
            "kind": "workspaceSync",
            "groupId": "grp-123",
            "groupName": "Crew",
            "hostComputer": "desk.evilnet",
            "remoteWorkspaceAccess": "readWrite",
            "workspaceBound": true
        });
        assert!(parse_and_verify_group_meta(&forged_net, "group-grp-123", "desk", "home", true).is_err());

        // Invalid groupId (path traversal / @) -> rejected.
        for bad_gid in ["", "../etc", "a/b", "grp@host", "a.b"] {
            let mut bad = valid.clone();
            bad["groupId"] = json!(bad_gid);
            assert!(
                parse_and_verify_group_meta(&bad, &format!("group-{bad_gid}"), "desk", "home", false).is_err(),
                "{bad_gid}"
            );
        }
    }

    #[tokio::test]
    async fn workspace_sync_updates_room_thread_silently_with_zero_dm_entries() {
        let dir = std::env::temp_dir().join(format!("codync-group-sync-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("codync.db")).unwrap();
        let bot = crate::chat::calls::context::tests::bot("coder", "Coder", "/tmp");
        store.save_bot(&bot).unwrap();
        let hub = Hub::new(
            store,
            "laptop".into(),
            crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
            "tok".into(),
            0,
        );
        let thread_id = crate::chat::group::chats::id("grp-sync", &bot.id);

        // Waking WorkspaceSync must be refused.
        let meta = RemoteGroupMeta {
            kind: RemoteGroupKind::WorkspaceSync,
            group_id: "grp-sync".into(),
            group_name: "Crew".into(),
            host_computer: "desk".into(),
            remote_workspace_access: RemoteWorkspaceAccess::ReadWrite,
            workspace_bound: true,
            revoked: false,
        };
        let ws = Some(crate::store::RemoteGroupWorkspace {
            host_computer: "desk".into(),
            group_id: "grp-sync".into(),
            access: RemoteWorkspaceAccess::ReadWrite,
        });
        assert!(apply_group_workspace_sync(&hub, &bot, &meta, ws.clone(), true, None).is_err());
        assert!(apply_group_workspace_sync(&hub, &bot, &meta, ws.clone(), false, Some("req-1")).is_err());

        // Silent bind.
        apply_group_workspace_sync(&hub, &bot, &meta, ws, false, None).unwrap();
        assert_eq!(hub.remote_workspace_for(&thread_id).map(|w| w.access), Some(RemoteWorkspaceAccess::ReadWrite));
        assert!(hub.store.messages_after(&Lane::main(&bot.id), 0, 10).unwrap().is_empty());

        // Silent downgrade to readOnly.
        let ws_ro = Some(crate::store::RemoteGroupWorkspace {
            host_computer: "desk".into(),
            group_id: "grp-sync".into(),
            access: RemoteWorkspaceAccess::ReadOnly,
        });
        apply_group_workspace_sync(
            &hub,
            &bot,
            &RemoteGroupMeta { remote_workspace_access: RemoteWorkspaceAccess::ReadOnly, ..meta.clone() },
            ws_ro,
            false,
            None,
        )
        .unwrap();
        assert_eq!(hub.remote_workspace_for(&thread_id).map(|w| w.access), Some(RemoteWorkspaceAccess::ReadOnly));
        assert!(hub.store.messages_after(&Lane::main(&bot.id), 0, 10).unwrap().is_empty());

        // Silent revoke.
        apply_group_workspace_sync(
            &hub,
            &bot,
            &RemoteGroupMeta { revoked: true, remote_workspace_access: RemoteWorkspaceAccess::Off, ..meta },
            None,
            false,
            None,
        )
        .unwrap();
        assert!(hub.remote_workspace_for(&thread_id).is_none());
        assert!(hub.store.bot(&thread_id).unwrap().is_none_or(|r| r.deleted));
        assert!(hub.store.messages_after(&Lane::main(&bot.id), 0, 10).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }
}
