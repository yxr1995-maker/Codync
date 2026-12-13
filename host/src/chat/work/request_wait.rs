//! Coordinates `BotRequest` turns that spawn child tasks via `add_task` (`EX-15`).
//!
//! Covers both request execution paths:
//! - Direct `Actor.active_request` (`delegated == true`, e.g. remote group chats / direct `Cmd::BotRequest`)
//! - Boxed `Source::Request` tasks (`hub.work.requests`, running in a thread bot under `maxThreads`)
//!
//! When a `BotRequest`'s primary turn ends normally after dispatching derived child tasks, the reply is parked
//! here while the parent box task frees its seat. Derived child tasks have `parent_request_id` set so their
//! terminal outcomes route back here rather than leaking as `Cmd::TaskReport` into the recipient's user chat.

use super::steer;
use super::tasks::{self, Status, Task};
use crate::LockExt;
use crate::chat::team::{BotRequest, MAX_REPLY_BYTES, RequestHeartbeat, no_reply};
use crate::hub::Hub;
use crate::store::BotConfig;
use anyhow::Result;
use codync_network::Access;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::AbortHandle;

/// Upper byte bound for each derived subtask's summary included in the aggregated reply.
const PER_CHILD_RESULT_BYTES: usize = 4_000;
/// Periodic W6-2A `Running` heartbeat cadence while a cross-computer request waits on subtasks.
const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum floor when overriding the heartbeat interval via `CODYNC_REQUEST_HEARTBEAT_MS` in tests.
const MIN_HEARTBEAT_MS: u64 = 50;

#[derive(Clone, Debug)]
pub(crate) struct ChildSpec {
    pub(crate) task_id: String,
    pub(crate) title: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ChildOutcome {
    pub(crate) title: String,
    pub(crate) status: Status,
    pub(crate) summary: String,
}

struct ActiveTurn {
    request_id: String,
    owner_bot: String,
    access: Access,
    children: Vec<ChildSpec>,
    early_outcomes: HashMap<String, ChildOutcome>,
    cancelled: bool,
}

struct PendingRequest {
    owner_bot: String,
    /// Present only for direct-actor requests (Path A, e.g. `groupchat-...`). `None` for boxed requests
    /// (Path B), whose `thread-<uuid>` retires cleanly once the first turn ends without cancelling the waiter.
    direct_actor_id: Option<String>,
    access: Access,
    request: Option<BotRequest>,
    main_reply: String,
    children: Vec<ChildSpec>,
    outcomes: HashMap<String, ChildOutcome>,
    heartbeat_abort: Option<AbortHandle>,
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        if let Some(handle) = self.heartbeat_abort.take() {
            handle.abort();
        }
    }
}

#[derive(Default)]
struct Inner {
    active: HashMap<String, ActiveTurn>,
    pending: HashMap<String, PendingRequest>,
    heartbeat_interval_override: Option<Duration>,
}

/// Host-lifetime coordinator for `BotRequest` turns waiting on derived `add_task` subtasks.
#[derive(Default)]
pub(crate) struct State {
    inner: Mutex<Inner>,
}

fn heartbeat_interval(inner: &Inner) -> Duration {
    if let Some(override_iv) = inner.heartbeat_interval_override {
        return override_iv;
    }
    if let Ok(raw) = std::env::var("CODYNC_REQUEST_HEARTBEAT_MS")
        && let Ok(ms) = raw.trim().parse::<u64>()
        && ms >= MIN_HEARTBEAT_MS
    {
        return Duration::from_millis(ms);
    }
    DEFAULT_HEARTBEAT_INTERVAL
}

/// Registers an active `BotRequest` turn for `actor_id`.
///
/// Re-invoking with the same `request_id` (e.g., fallback retry within the same turn) preserves already
/// recorded children, early outcomes, and any `cancelled` state so derived tasks are never orphaned.
pub(crate) fn begin_turn(hub: &Hub, actor_id: &str, owner_bot: &str, request_id: &str, access: Access) {
    let mut inner = hub.work.request_wait.inner.locked();
    if let Some(existing) = inner.active.get_mut(actor_id)
        && existing.request_id == request_id
    {
        owner_bot.clone_into(&mut existing.owner_bot);
        existing.access = access;
        return;
    }
    inner.active.insert(
        actor_id.to_owned(),
        ActiveTurn {
            request_id: request_id.to_owned(),
            owner_bot: owner_bot.to_owned(),
            access,
            children: Vec::new(),
            early_outcomes: HashMap::new(),
            cancelled: false,
        },
    );
}

/// Returns `(request_id, owner_bot, access)` if `actor_id` is currently running a non-cancelled `BotRequest` turn.
pub(crate) fn active_for_actor(hub: &Hub, actor_id: &str) -> Option<(String, String, Access)> {
    let inner = hub.work.request_wait.inner.locked();
    inner.active.get(actor_id).filter(|a| !a.cancelled).map(|a| (a.request_id.clone(), a.owner_bot.clone(), a.access))
}

/// Whether `actor_id`'s active `BotRequest` turn is live and has already added one or more child tasks.
pub(crate) fn has_children_for_actor(hub: &Hub, actor_id: &str) -> bool {
    hub.work.request_wait.inner.locked().active.get(actor_id).is_some_and(|a| !a.cancelled && !a.children.is_empty())
}

/// Associates a newly added child task with `actor_id`'s active `BotRequest` turn only if that exact
/// `expected_request_id` is still active and has not been cancelled.
pub(crate) fn record_child_for_request(
    hub: &Hub,
    actor_id: &str,
    expected_request_id: &str,
    task_id: &str,
    title: &str,
) -> bool {
    let mut inner = hub.work.request_wait.inner.locked();
    let Some(active) = inner.active.get_mut(actor_id) else {
        return false;
    };
    if active.cancelled || active.request_id != expected_request_id {
        return false;
    }
    if !active.children.iter().any(|c| c.task_id == task_id) {
        active.children.push(ChildSpec { task_id: task_id.to_owned(), title: title.to_owned() });
    }
    true
}

#[cfg(test)]
pub(crate) fn record_child(hub: &Hub, actor_id: &str, task_id: &str, title: &str) -> Option<String> {
    let mut inner = hub.work.request_wait.inner.locked();
    let active = inner.active.get_mut(actor_id).filter(|a| !a.cancelled)?;
    if !active.children.iter().any(|c| c.task_id == task_id) {
        active.children.push(ChildSpec { task_id: task_id.to_owned(), title: title.to_owned() });
    }
    Some(active.request_id.clone())
}

/// Returns the parent request's `Access` ceiling while active or parked, if still known.
pub(crate) fn access_for_request(hub: &Hub, request_id: &str) -> Option<Access> {
    let inner = hub.work.request_wait.inner.locked();
    inner
        .pending
        .get(request_id)
        .map(|p| p.access)
        .or_else(|| inner.active.values().find(|a| a.request_id == request_id).map(|a| a.access))
}

/// Finishes `request` immediately when no child tasks exist (or on failure/stop, cascade-stopping children),
/// or parks `request` until all derived child tasks reach terminal states.
pub(crate) fn finish_or_park(
    hub: &Arc<Hub>,
    actor_id: &str,
    direct_actor_id: Option<String>,
    request: BotRequest,
    main_reply: Result<String>,
    stopped: bool,
) {
    struct Immediate {
        request: BotRequest,
        child_ids_to_stop: Option<(String, Vec<String>)>,
        main_reply: Result<String>,
        cancelled: bool,
    }

    enum Step {
        Immediate(Box<Immediate>),
        CheckBox { request_id: String, owner_bot: String },
    }

    let step = {
        let mut inner = hub.work.request_wait.inner.locked();
        let active = inner.active.remove(actor_id);
        match active {
            Some(active) if active.cancelled => {
                let child_ids = (!active.children.is_empty())
                    .then(|| (active.owner_bot, active.children.into_iter().map(|c| c.task_id).collect()));
                Step::Immediate(Box::new(Immediate {
                    request,
                    child_ids_to_stop: child_ids,
                    main_reply: Err(no_reply::stopped()),
                    cancelled: true,
                }))
            }
            Some(active) if !active.children.is_empty() => {
                if stopped || main_reply.is_err() {
                    let child_ids = active.children.iter().map(|c| c.task_id.clone()).collect();
                    Step::Immediate(Box::new(Immediate {
                        request,
                        child_ids_to_stop: Some((active.owner_bot, child_ids)),
                        main_reply,
                        cancelled: stopped,
                    }))
                } else {
                    let main_text = main_reply.unwrap_or_default();
                    let request_id = active.request_id;
                    let owner_bot = active.owner_bot;
                    // Transition atomically into `pending` before releasing the lock so any concurrent
                    // `on_child_terminal` sees the waiter with zero gap.
                    inner.pending.insert(
                        request_id.clone(),
                        PendingRequest {
                            owner_bot: owner_bot.clone(),
                            direct_actor_id,
                            access: active.access,
                            request: Some(request),
                            main_reply: main_text,
                            children: active.children,
                            outcomes: active.early_outcomes,
                            heartbeat_abort: None,
                        },
                    );
                    Step::CheckBox { request_id, owner_bot }
                }
            }
            _ => Step::Immediate(Box::new(Immediate {
                request,
                child_ids_to_stop: None,
                main_reply,
                cancelled: stopped,
            })),
        }
    };

    match step {
        Step::Immediate(done) => {
            if let Some((owner_bot, child_ids)) = done.child_ids_to_stop {
                stop_children(hub, &owner_bot, &child_ids);
            }
            done.request.complete(done.main_reply, done.cancelled);
        }
        Step::CheckBox { request_id, owner_bot } => {
            settle_or_arm_parked(hub, &request_id, &owner_bot);
        }
    }
}

/// Reconciles a freshly parked `PendingRequest` against current box state, either completing it if all
/// children already terminated or arming periodic W6-2A heartbeats and dispatching the owner's box.
fn settle_or_arm_parked(hub: &Arc<Hub>, request_id: &str, owner_bot: &str) {
    let box_tasks = tasks::load(&hub.store, owner_bot);
    let mut completed: Option<(PendingRequest, String)> = None;
    let mut initial_hb: Option<RequestHeartbeat> = None;

    {
        let mut inner = hub.work.request_wait.inner.locked();
        let interval = heartbeat_interval(&inner);
        let Some(p) = inner.pending.get_mut(request_id) else {
            return;
        };
        for spec in &p.children {
            if p.outcomes.contains_key(&spec.task_id) {
                continue;
            }
            match box_tasks.iter().find(|t| t.id == spec.task_id) {
                Some(t) if t.status.ended() => {
                    p.outcomes.insert(spec.task_id.clone(), outcome_from_task(t));
                }
                Some(_) => {}
                None => {
                    p.outcomes.insert(
                        spec.task_id.clone(),
                        ChildOutcome {
                            title: spec.title.clone(),
                            status: Status::Stopped,
                            summary: "Task is no longer in the box.".to_owned(),
                        },
                    );
                }
            }
        }
        if all_children_terminal(p) {
            if let Some(done) = inner.pending.remove(request_id) {
                let text = aggregate_reply(&done.main_reply, &done.children, &done.outcomes);
                completed = Some((done, text));
            }
        } else if let Some(hb) = p.request.as_ref().and_then(BotRequest::heartbeat_handle) {
            initial_hb = Some(hb.clone());
            p.heartbeat_abort = spawn_heartbeat_task(hub, request_id, hb, interval);
        }
    }

    if let Some((mut done, text)) = completed {
        if let Some(req) = done.request.take() {
            req.complete(Ok(text), false);
        }
        return;
    }

    if let Some(hb) = initial_hb {
        hb.send(3);
    }
    super::dispatch(hub, owner_bot);
}

fn spawn_heartbeat_task(
    hub: &Arc<Hub>,
    request_id: &str,
    hb: RequestHeartbeat,
    interval: Duration,
) -> Option<AbortHandle> {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return None;
    };
    let weak = Arc::downgrade(hub);
    let req_id = request_id.to_owned();
    let handle = runtime.spawn(async move {
        let mut seq: u32 = 4;
        loop {
            tokio::time::sleep(interval).await;
            let Some(hub) = weak.upgrade() else { return };
            if hub.routines.stopping() {
                return;
            }
            let still_pending = hub.work.request_wait.inner.locked().pending.contains_key(&req_id);
            if !still_pending {
                return;
            }
            hb.send(seq);
            seq = seq.saturating_add(1);
        }
    });
    Some(handle.abort_handle())
}

fn all_children_terminal(p: &PendingRequest) -> bool {
    p.children.iter().all(|c| p.outcomes.contains_key(&c.task_id))
}

/// Records a derived child task reaching a terminal state (`Done` / `Failed` / `Stopped`) and completes
/// the parent `BotRequest` once all derived children have finished.
pub(super) fn on_child_terminal(hub: &Hub, request_id: &str, task: &Task) {
    record_child_outcome(hub, request_id, &task.id, outcome_from_task(task));
}

/// Synthesizes a `Stopped` outcome when a waiting derived child task is dropped via `drop_task`.
pub(super) fn on_child_dropped(hub: &Hub, task: &Task) {
    let Some(req_id) = task.parent_request_id.as_deref() else {
        return;
    };
    record_child_outcome(
        hub,
        req_id,
        &task.id,
        ChildOutcome {
            title: task.title.clone(),
            status: Status::Stopped,
            summary: "Task was dropped before finishing.".to_owned(),
        },
    );
}

fn record_child_outcome(hub: &Hub, request_id: &str, task_id: &str, outcome: ChildOutcome) {
    let completed: Option<(PendingRequest, String)> = {
        let mut inner = hub.work.request_wait.inner.locked();
        if let Some(p) = inner.pending.get_mut(request_id) {
            p.outcomes.insert(task_id.to_owned(), outcome);
            if all_children_terminal(p) {
                inner.pending.remove(request_id).map(|done| {
                    let text = aggregate_reply(&done.main_reply, &done.children, &done.outcomes);
                    (done, text)
                })
            } else {
                None
            }
        } else {
            if let Some(active) = inner.active.values_mut().find(|a| a.request_id == request_id) {
                active.early_outcomes.insert(task_id.to_owned(), outcome);
            }
            None
        }
    };

    if let Some((mut done, text)) = completed
        && let Some(req) = done.request.take()
    {
        req.complete(Ok(text), false);
    }
}

/// Cancels a parked (or active-turn) `BotRequest` by `request_id` and cascade-stops its derived children.
///
/// Returns `true` if a parked `PendingRequest` was settled here; returns `false` if not parked (still
/// cascade-stopping any children already recorded on an active turn so caller stops the parent turn/task).
pub(crate) fn cancel_request(hub: &Arc<Hub>, request_id: &str) -> bool {
    let (parked, active_children) = {
        let mut inner = hub.work.request_wait.inner.locked();
        let parked = inner.pending.remove(request_id);
        let active_children = if parked.is_none() {
            inner.active.values_mut().find(|a| a.request_id == request_id).map(|a| {
                a.cancelled = true;
                (a.owner_bot.clone(), a.children.drain(..).map(|c| c.task_id).collect::<Vec<_>>())
            })
        } else {
            None
        };
        (parked, active_children)
    };

    if let Some(mut done) = parked {
        let child_ids: Vec<String> = done.children.iter().map(|c| c.task_id.clone()).collect();
        stop_children(hub, &done.owner_bot, &child_ids);
        if let Some(req) = done.request.take() {
            req.complete(Err(no_reply::stopped()), true);
        }
        return true;
    }

    if let Some((owner_bot, child_ids)) = active_children
        && !child_ids.is_empty()
    {
        stop_children(hub, &owner_bot, &child_ids);
    }
    false
}

/// Cancels all parked requests owned by `owner_bot` and cascade-stops their children (used by `stopWork` all).
pub(crate) fn cancel_for_owner(hub: &Arc<Hub>, owner_bot: &str) {
    let (removed_pending, active_children) = {
        let mut inner = hub.work.request_wait.inner.locked();
        let ids: Vec<String> =
            inner.pending.iter().filter(|(_, p)| p.owner_bot == owner_bot).map(|(id, _)| id.clone()).collect();
        let mut removed = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(p) = inner.pending.remove(&id) {
                removed.push(p);
            }
        }
        let mut active_kids = Vec::new();
        for a in inner.active.values_mut().filter(|a| a.owner_bot == owner_bot) {
            a.cancelled = true;
            active_kids.extend(a.children.drain(..).map(|c| c.task_id));
        }
        (removed, active_kids)
    };

    if !active_children.is_empty() {
        stop_children(hub, owner_bot, &active_children);
    }
    for mut done in removed_pending {
        let child_ids: Vec<String> = done.children.iter().map(|c| c.task_id.clone()).collect();
        stop_children(hub, &done.owner_bot, &child_ids);
        if let Some(req) = done.request.take() {
            req.complete(Err(no_reply::stopped()), true);
        }
    }
}

/// Cancels all parked requests owned by a deleted bot (`work::forget`) using `&Hub`.
pub(crate) fn forget_owner(hub: &Hub, owner_bot: &str) {
    let removed = {
        let mut inner = hub.work.request_wait.inner.locked();
        inner.active.retain(|_, a| a.owner_bot != owner_bot);
        let ids: Vec<String> =
            inner.pending.iter().filter(|(_, p)| p.owner_bot == owner_bot).map(|(id, _)| id.clone()).collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(p) = inner.pending.remove(&id) {
                out.push(p);
            }
        }
        out
    };
    for mut done in removed {
        if let Some(req) = done.request.take() {
            req.complete(Err(no_reply::stopped()), true);
        }
    }
}

/// Cancels active/parked state for an unstarted or start-failed turn on `actor_id` and stops any children.
pub(crate) fn abandon_turn_and_stop_children(hub: &Arc<Hub>, actor_id: &str) {
    let removed = hub.work.request_wait.inner.locked().active.remove(actor_id);
    if let Some(active) = removed
        && !active.children.is_empty()
    {
        let child_ids: Vec<String> = active.children.into_iter().map(|c| c.task_id).collect();
        stop_children(hub, &active.owner_bot, &child_ids);
    }
}

/// Handles actor shutdown (`Actor::run` exit).
///
/// During whole-host shutdown (`hub.routines.stopping()`), heartbeats abort and `BotRequest`s drop silently so
/// `MessageLifetime::drop` leaves notices `Sent` for `team::restart::restore`.
/// Outside host shutdown:
/// - Box thread retirement (`cfg.in_box()`) MUST NOT cancel parked requests it handed off (`direct_actor_id: None`).
/// - Group chat actors cancel only `direct_actor_id == Some(cfg.id)` parked requests.
/// - Owner bot shutdown cancels all `owner_bot == cfg.id` parked requests.
pub(crate) fn on_actor_shutdown(hub: &Arc<Hub>, cfg: &BotConfig) {
    let stopping = hub.routines.stopping();
    let (active, pending_to_finish) = {
        let mut inner = hub.work.request_wait.inner.locked();
        let active = inner.active.remove(&cfg.id);
        let pending_ids: Vec<String> = if stopping {
            inner
                .pending
                .iter()
                .filter(|(_, p)| p.owner_bot == cfg.id || p.direct_actor_id.as_deref() == Some(cfg.id.as_str()))
                .map(|(id, _)| id.clone())
                .collect()
        } else if cfg.in_box() {
            Vec::new()
        } else if cfg.is_group_chat() {
            inner
                .pending
                .iter()
                .filter(|(_, p)| p.direct_actor_id.as_deref() == Some(cfg.id.as_str()))
                .map(|(id, _)| id.clone())
                .collect()
        } else {
            inner.pending.iter().filter(|(_, p)| p.owner_bot == cfg.id).map(|(id, _)| id.clone()).collect()
        };
        let mut drained = Vec::with_capacity(pending_ids.len());
        for id in pending_ids {
            if let Some(p) = inner.pending.remove(&id) {
                drained.push(p);
            }
        }
        (active, drained)
    };

    if stopping {
        drop(active);
        drop(pending_to_finish);
        return;
    }

    if let Some(active) = active
        && !active.children.is_empty()
    {
        let child_ids: Vec<String> = active.children.into_iter().map(|c| c.task_id).collect();
        stop_children(hub, &active.owner_bot, &child_ids);
    }

    for mut done in pending_to_finish {
        let child_ids: Vec<String> = done.children.iter().map(|c| c.task_id.clone()).collect();
        stop_children(hub, &done.owner_bot, &child_ids);
        if let Some(req) = done.request.take() {
            req.complete(Err(anyhow::anyhow!("recipient shut down")), true);
        }
    }
}

/// Cancels any active or parked requests triggered by a direct-actor Stop (`Actor::stop` on `groupchat-...`).
pub(crate) fn cancel_direct_actor(hub: &Arc<Hub>, direct_actor_id: &str) {
    let (removed, active_children) = {
        let mut inner = hub.work.request_wait.inner.locked();
        let ids: Vec<String> = inner
            .pending
            .iter()
            .filter(|(_, p)| p.direct_actor_id.as_deref() == Some(direct_actor_id))
            .map(|(id, _)| id.clone())
            .collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(p) = inner.pending.remove(&id) {
                out.push(p);
            }
        }
        let active_children = inner.active.get_mut(direct_actor_id).map(|a| {
            a.cancelled = true;
            (a.owner_bot.clone(), a.children.drain(..).map(|c| c.task_id).collect::<Vec<_>>())
        });
        (out, active_children)
    };
    if let Some((owner_bot, child_ids)) = active_children
        && !child_ids.is_empty()
    {
        stop_children(hub, &owner_bot, &child_ids);
    }
    for mut done in removed {
        let child_ids: Vec<String> = done.children.iter().map(|c| c.task_id.clone()).collect();
        stop_children(hub, &done.owner_bot, &child_ids);
        if let Some(req) = done.request.take() {
            req.complete(Err(no_reply::stopped()), true);
        }
    }
}

fn stop_children(hub: &Arc<Hub>, owner_bot: &str, child_ids: &[String]) {
    for child_id in child_ids {
        if let Err(error) = steer::stop(hub, owner_bot, Some(child_id)) {
            let msg = error.to_string();
            if !msg.contains("already ended") && !msg.contains("no such") {
                tracing::debug!(bot = owner_bot, task = child_id, error = msg, "could not stop derived child task");
            }
        }
    }
}

fn outcome_from_task(task: &Task) -> ChildOutcome {
    let report_summary = task.report.as_ref().map(|r| match &r.outcome {
        Ok(text) => text.clone(),
        Err(why) => why.clone(),
    });
    let summary = report_summary
        .or_else(|| task.result.clone())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match task.status {
            Status::Done => "Completed.".to_owned(),
            Status::Failed => "Task failed without details.".to_owned(),
            Status::Stopped => "Task was stopped before finishing.".to_owned(),
            Status::Waiting | Status::Working | Status::NeedsYou => "Ended.".to_owned(),
        });
    ChildOutcome { title: task.title.clone(), status: task.status, summary }
}

/// Formats the main-turn reply together with all derived subtask results in creation order, bounded by
/// `MAX_REPLY_BYTES`.
pub(crate) fn aggregate_reply(
    main_reply: &str,
    children: &[ChildSpec],
    outcomes: &HashMap<String, ChildOutcome>,
) -> String {
    let mut out = String::new();
    let main_trimmed = main_reply.trim();
    if !main_trimmed.is_empty() {
        out.push_str(main_trimmed);
        out.push_str("\n\n");
    }
    out.push_str("[Subtask results]\n");
    for spec in children {
        append_child(&mut out, spec, outcomes);
    }
    codync_agent::acp::truncate(out.trim_end(), MAX_REPLY_BYTES)
}

fn append_child(out: &mut String, spec: &ChildSpec, outcomes: &HashMap<String, ChildOutcome>) {
    let outcome = outcomes.get(&spec.task_id);
    let title = outcome.map_or(spec.title.as_str(), |o| o.title.as_str());
    let status = match outcome.map(|o| o.status) {
        Some(Status::Done) => "done",
        Some(Status::Failed) => "failed",
        Some(Status::Stopped) | None => "stopped",
        Some(Status::Waiting | Status::Working | Status::NeedsYou) => "ended",
    };
    let raw_summary = outcome.map_or("Ended without a result.", |o| o.summary.as_str());
    let summary = codync_agent::acp::truncate(raw_summary.trim(), PER_CHILD_RESULT_BYTES);
    let _ = writeln!(out, "- {title} ({}) [{status}]:", spec.task_id);
    if summary.is_empty() {
        let _ = writeln!(out, "  (empty)");
    } else {
        for line in summary.lines() {
            let _ = writeln!(out, "  {line}");
        }
    }
}

#[cfg(test)]
impl State {
    pub(crate) fn set_heartbeat_interval_for_test(&self, interval: Duration) {
        self.inner.locked().heartbeat_interval_override = Some(interval);
    }

    pub(crate) fn pending_count_for_test(&self) -> usize {
        self.inner.locked().pending.len()
    }
}

#[cfg(test)]
pub(crate) fn insert_test_derived_child(hub: &Hub, owner_bot: &str, task_id: &str, title: &str, request_id: &str) {
    let child: Task = serde_json::from_value(serde_json::json!({
        "id": task_id,
        "title": title,
        "brief": "work",
        "status": "working",
        "order": 1,
        "createdAt": 0,
        "parentRequestId": request_id,
    }))
    .expect("valid test derived child");
    tasks::change(hub, owner_bot, |tasks| {
        tasks.push(child);
        Ok(())
    })
    .expect("save test derived child");
}

#[cfg(test)]
pub(crate) fn task_status_for_test(hub: &Hub, owner_bot: &str, task_id: &str) -> Option<Status> {
    tasks::load(&hub.store, owner_bot).into_iter().find(|t| t.id == task_id).map(|t| t.status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn aggregate_reply_combines_main_and_multiple_children_bounded() {
        let children = vec![
            ChildSpec { task_id: "t1".into(), title: "Audit auth".into() },
            ChildSpec { task_id: "t2".into(), title: "Run tests".into() },
            ChildSpec { task_id: "t3".into(), title: "Stopped task".into() },
        ];
        let huge = "x".repeat(PER_CHILD_RESULT_BYTES + 1_000);
        let outcomes = HashMap::from([
            ("t1".to_owned(), ChildOutcome { title: "Audit auth".into(), status: Status::Done, summary: huge }),
            (
                "t2".to_owned(),
                ChildOutcome { title: "Run tests".into(), status: Status::Failed, summary: "2 tests failed".into() },
            ),
            (
                "t3".to_owned(),
                ChildOutcome { title: "Stopped task".into(), status: Status::Stopped, summary: "User stopped".into() },
            ),
        ]);
        let combined = aggregate_reply("Delegated three checks.", &children, &outcomes);
        assert!(combined.starts_with("Delegated three checks.\n\n[Subtask results]\n"));
        assert!(combined.contains("- Audit auth (t1) [done]:"));
        assert!(combined.contains("- Run tests (t2) [failed]:\n  2 tests failed"));
        assert!(combined.contains("- Stopped task (t3) [stopped]:\n  User stopped"));
        assert!(combined.len() <= MAX_REPLY_BYTES);
    }

    #[test]
    fn outcome_already_recorded_before_park_completes_immediately() {
        let hub = crate::chat::calls::context::tests::hub();
        let req = BotRequest::test_request(&hub, "Check repo", Access::Allow);
        let req_id = req.request_id().to_owned();
        begin_turn(&hub, "thread-req", "owner-bot", &req_id, Access::Allow);
        record_child(&hub, "thread-req", "child-1", "Check");
        let child_task: Task = serde_json::from_value(json!({
            "id": "child-1",
            "title": "Check",
            "brief": "b",
            "status": "done",
            "order": 1,
            "createdAt": 0,
            "result": "Early bird result",
            "parentRequestId": req_id,
        }))
        .expect("task");
        on_child_terminal(&hub, &req_id, &child_task);
        finish_or_park(&hub, "thread-req", None, req, Ok("Main done".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
    }

    #[tokio::test]
    async fn thread_retirement_after_park_does_not_cancel_pending_request() {
        let hub = crate::chat::calls::context::tests::hub();
        let req = BotRequest::test_request(&hub, "Work", Access::Allow);
        let req_id = req.request_id().to_owned();
        begin_turn(&hub, "thread-req", "owner-bot", &req_id, Access::Allow);
        record_child(&hub, "thread-req", "child-1", "Subtask");
        let child_task: Task = serde_json::from_value(json!({
            "id": "child-1",
            "title": "Subtask",
            "brief": "b",
            "status": "working",
            "order": 1,
            "createdAt": 0,
            "parentRequestId": req_id,
        }))
        .expect("task");
        tasks::change(&hub, "owner-bot", |tasks| {
            tasks.push(child_task);
            Ok(())
        })
        .expect("save child");

        finish_or_park(&hub, "thread-req", None, req, Ok("Started child".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 1);

        let thread_cfg: BotConfig = serde_json::from_value(json!({
            "id": "thread-req",
            "name": "Thread",
            "backend": "claude",
            "threadOf": "owner-bot",
        }))
        .expect("cfg");
        on_actor_shutdown(&hub, &thread_cfg);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 1);

        cancel_for_owner(&hub, "owner-bot");
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
    }

    #[tokio::test]
    async fn path_a_direct_actor_parks_and_completes_on_child_terminal_or_stop() {
        let hub = crate::chat::calls::context::tests::hub();
        let owner: BotConfig = serde_json::from_value(json!({
            "id": "owner-a",
            "name": "OwnerA",
            "backend": "claude",
            "cwd": "/tmp"
        }))
        .unwrap();
        hub.store.save_bot(&owner).unwrap();
        let mut actor_cfg = owner.clone();
        actor_cfg.id = "groupchat-g1.owner-a".into();
        actor_cfg.thread_of = Some("owner-a".into());
        hub.store.save_bot(&actor_cfg).unwrap();

        let req = BotRequest::test_request(&hub, "Direct request", Access::Allow);
        let req_id = req.request_id().to_owned();
        begin_turn(&hub, &actor_cfg.id, "owner-a", &req_id, Access::Allow);
        record_child(&hub, &actor_cfg.id, "c1", "Child 1");
        tasks::change(&hub, "owner-a", |tasks| {
            tasks.push(
                serde_json::from_value(json!({
                    "id": "c1",
                    "title": "Child 1",
                    "brief": "work",
                    "status": "working",
                    "order": 1,
                    "createdAt": 0,
                    "parentRequestId": req_id,
                }))
                .unwrap(),
            );
            Ok(())
        })
        .unwrap();

        finish_or_park(&hub, &actor_cfg.id, Some(actor_cfg.id.clone()), req, Ok("Delegated".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 1);

        // Path A direct actor Stop cancels the parked waiter and cascade-stops child c1.
        cancel_direct_actor(&hub, &actor_cfg.id);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
        let c1 = tasks::load(&hub.store, "owner-a").into_iter().find(|t| t.id == "c1").unwrap();
        assert_eq!(c1.status, Status::Stopped);
    }

    #[tokio::test]
    async fn host_shutdown_leaves_parked_and_pick_up_clears_orphaned_derived_subtasks() {
        let hub = crate::chat::calls::context::tests::hub();
        let owner: BotConfig = serde_json::from_value(json!({
            "id": "owner-s",
            "name": "OwnerS",
            "backend": "claude",
            "cwd": "/tmp"
        }))
        .unwrap();
        hub.store.save_bot(&owner).unwrap();

        // Save unfinished and ended derived child tasks to disk before restart.
        tasks::change(&hub, "owner-s", |tasks| {
            tasks.push(
                serde_json::from_value(json!({
                    "id": "unfinished-child",
                    "title": "Unfinished",
                    "brief": "b",
                    "status": "working",
                    "order": 1,
                    "createdAt": 0,
                    "parentRequestId": "test-request"
                }))
                .unwrap(),
            );
            tasks.push(
                serde_json::from_value(json!({
                    "id": "ended-child",
                    "title": "Ended",
                    "brief": "b",
                    "status": "done",
                    "order": 2,
                    "createdAt": 0,
                    "parentRequestId": "test-request",
                    "report": {"task": "ended-child", "title": "Ended", "outcome": {"Ok": "ok"}, "hops": 0}
                }))
                .unwrap(),
            );
            Ok(())
        })
        .unwrap();

        let req = BotRequest::test_request(&hub, "Work", Access::Allow);
        let req_id = req.request_id().to_owned();
        begin_turn(&hub, "thread-req", "owner-s", &req_id, Access::Allow);
        record_child(&hub, "thread-req", "unfinished-child", "Unfinished");
        finish_or_park(&hub, "thread-req", None, req, Ok("Started".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 1);

        // Simulate host shutdown: `routines.stop()` sets stopping() == true so `MessageLifetime::drop`
        // leaves notices non-terminal for `team::restart::restore`.
        hub.routines.stop().await;
        on_actor_shutdown(&hub, &owner);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);

        // Next host boot `pick_up` drops unfinished derived child tasks and clears stale child reports.
        super::super::pick_up(&hub, "owner-s").unwrap();
        let after = tasks::load(&hub.store, "owner-s");
        assert!(after.iter().all(|t| t.id != "unfinished-child"), "unfinished child removed on restart");
        let ended = after.iter().find(|t| t.id == "ended-child").expect("ended child kept without report");
        assert!(ended.report.is_none(), "stale derived child report cleared on restart");
    }

    #[tokio::test]
    async fn cancel_request_while_active_marks_cancelled_and_prevents_completed_race() {
        let hub = crate::chat::calls::context::tests::hub();
        let owner: BotConfig = serde_json::from_value(json!({
            "id": "owner-c1",
            "name": "OwnerC1",
            "backend": "claude",
            "cwd": "/tmp"
        }))
        .unwrap();
        hub.store.save_bot(&owner).unwrap();
        let mut sender_rx = hub.attach_bot_for_test("sender-1");
        let notice = hub
            .store
            .insert_entry(
                &crate::store::Lane::main("sender-1"),
                crate::store::EntryKind::Notice,
                1,
                &json!({"heading": "Messaged OwnerC1", "delegationId": "req-race-1", "status": "sent"}),
            )
            .unwrap();
        let req = BotRequest::test_local_request(&hub, "req-race-1", "sender-1", &notice.id, "Check", Access::Allow);
        insert_test_derived_child(&hub, "owner-c1", "child-race-1", "Child race", "req-race-1");

        begin_turn(&hub, "thread-race-1", "owner-c1", "req-race-1", Access::Allow);
        assert!(record_child_for_request(&hub, "thread-race-1", "req-race-1", "child-race-1", "Child race"));

        // Cancel hits active phase before finish_or_park: must mark cancelled and drain/stop children.
        assert!(!cancel_request(&hub, "req-race-1"));
        assert!(active_for_actor(&hub, "thread-race-1").is_none());
        assert!(!has_children_for_actor(&hub, "thread-race-1"));
        assert!(!record_child_for_request(&hub, "thread-race-1", "req-race-1", "child-late", "Late child"));
        assert_eq!(task_status_for_test(&hub, "owner-c1", "child-race-1"), Some(Status::Stopped));

        // Even if a retry re-invokes begin_turn with the same request_id, `cancelled` stays preserved.
        begin_turn(&hub, "thread-race-1", "owner-c1", "req-race-1", Access::Allow);
        finish_or_park(&hub, "thread-race-1", None, req, Ok("done".into()), false);

        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
        assert_eq!(hub.store.entry(&notice.id).unwrap().data["status"], "cancelled");
        match sender_rx.try_recv().expect("sender receives BotReply") {
            crate::agent::bot::Cmd::BotReply(reply) => {
                assert_eq!(reply.request_id(), "req-race-1");
                assert!(reply.outcome().is_err(), "cancelled active turn must never reply Ok");
            }
            _other => panic!("expected Cmd::BotReply"),
        }
    }

    #[tokio::test]
    async fn cancel_for_owner_while_active_marks_cancelled_and_prevents_completed_race() {
        let hub = crate::chat::calls::context::tests::hub();
        let owner: BotConfig = serde_json::from_value(json!({
            "id": "owner-c2",
            "name": "OwnerC2",
            "backend": "claude",
            "cwd": "/tmp"
        }))
        .unwrap();
        hub.store.save_bot(&owner).unwrap();
        let mut sender_rx = hub.attach_bot_for_test("sender-2");
        let notice = hub
            .store
            .insert_entry(
                &crate::store::Lane::main("sender-2"),
                crate::store::EntryKind::Notice,
                1,
                &json!({"heading": "Messaged OwnerC2", "delegationId": "req-race-2", "status": "sent"}),
            )
            .unwrap();
        let req = BotRequest::test_local_request(&hub, "req-race-2", "sender-2", &notice.id, "Check", Access::Allow);
        insert_test_derived_child(&hub, "owner-c2", "child-race-2", "Child race 2", "req-race-2");

        begin_turn(&hub, "thread-race-2", "owner-c2", "req-race-2", Access::Allow);
        assert!(record_child_for_request(&hub, "thread-race-2", "req-race-2", "child-race-2", "Child race 2"));

        cancel_for_owner(&hub, "owner-c2");
        assert!(active_for_actor(&hub, "thread-race-2").is_none());
        assert_eq!(task_status_for_test(&hub, "owner-c2", "child-race-2"), Some(Status::Stopped));

        finish_or_park(&hub, "thread-race-2", None, req, Ok("done".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
        assert_eq!(hub.store.entry(&notice.id).unwrap().data["status"], "cancelled");
        match sender_rx.try_recv().expect("sender receives BotReply") {
            crate::agent::bot::Cmd::BotReply(reply) => {
                assert_eq!(reply.request_id(), "req-race-2");
                assert!(reply.outcome().is_err(), "stopWork while active must settle Cancelled");
            }
            _other => panic!("expected Cmd::BotReply"),
        }
    }
}
