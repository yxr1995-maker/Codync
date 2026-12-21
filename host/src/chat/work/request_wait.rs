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
use crate::chat::team::{BotRequest, MAX_REPLY_BYTES, RequestHeartbeat, RequestStatus, no_reply, relay};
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

#[derive(Clone, Debug)]
pub(crate) struct RelayChildSpec {
    pub(crate) request_id: String,
    pub(crate) target_name: String,
}

#[derive(Clone, Debug)]
pub(crate) struct RelayChildOutcome {
    pub(crate) target_name: String,
    pub(crate) status: RequestStatus,
    pub(crate) outcome: std::result::Result<String, String>,
}

struct ActiveTurn {
    request_id: String,
    owner_bot: String,
    access: Access,
    children: Vec<ChildSpec>,
    early_outcomes: HashMap<String, ChildOutcome>,
    child_relays: Vec<RelayChildSpec>,
    early_relay_outcomes: HashMap<String, RelayChildOutcome>,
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
    child_relays: Vec<RelayChildSpec>,
    relay_outcomes: HashMap<String, RelayChildOutcome>,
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
            child_relays: Vec::new(),
            early_relay_outcomes: HashMap::new(),
            cancelled: false,
        },
    );
}

/// Removes an active `BotRequest` turn entry for `actor_id` when no derived children were added.
pub(crate) fn clear_actor(hub: &Hub, actor_id: &str) {
    hub.work.request_wait.inner.locked().active.remove(actor_id);
}

/// Returns `(request_id, owner_bot, access)` if `actor_id` is currently running a non-cancelled `BotRequest` turn.
pub(crate) fn active_for_actor(hub: &Hub, actor_id: &str) -> Option<(String, String, Access)> {
    let inner = hub.work.request_wait.inner.locked();
    inner.active.get(actor_id).filter(|a| !a.cancelled).map(|a| (a.request_id.clone(), a.owner_bot.clone(), a.access))
}

/// Whether a direct actor's active request or a request it parked still waits for a child.
/// A rollover must not erase its pending turn's context.
pub(crate) fn waits_for_actor(hub: &Hub, actor_id: &str) -> bool {
    let inner = hub.work.request_wait.inner.locked();
    inner.active.get(actor_id).is_some_and(|turn| !turn.cancelled)
        || inner.pending.values().any(|pending| pending.direct_actor_id.as_deref() == Some(actor_id))
}

/// Whether `actor_id`'s active `BotRequest` turn is live and has already added one or more child tasks or child relays.
pub(crate) fn has_children_for_actor(hub: &Hub, actor_id: &str) -> bool {
    hub.work
        .request_wait
        .inner
        .locked()
        .active
        .get(actor_id)
        .is_some_and(|a| !a.cancelled && (!a.children.is_empty() || !a.child_relays.is_empty()))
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

/// Associates a newly spawned child relay `message_bot` request with `actor_id`'s active `BotRequest` turn
/// only if `expected_request_id` is still active and has not been cancelled.
pub(crate) fn record_child_relay_for_request(
    hub: &Hub,
    actor_id: &str,
    expected_request_id: &str,
    child_request_id: &str,
    target_name: &str,
) -> bool {
    let mut inner = hub.work.request_wait.inner.locked();
    let Some(active) = inner.active.get_mut(actor_id) else {
        return false;
    };
    if active.cancelled || active.request_id != expected_request_id {
        return false;
    }
    if !active.child_relays.iter().any(|c| c.request_id == child_request_id) {
        active
            .child_relays
            .push(RelayChildSpec { request_id: child_request_id.to_owned(), target_name: target_name.to_owned() });
    }
    true
}

/// Removes a previously recorded child relay spec when delivery fails before admission.
pub(crate) fn rollback_child_relay(hub: &Hub, actor_id: &str, expected_request_id: &str, child_request_id: &str) {
    let mut inner = hub.work.request_wait.inner.locked();
    if let Some(active) = inner.active.get_mut(actor_id)
        && active.request_id == expected_request_id
    {
        active.child_relays.retain(|c| c.request_id != child_request_id);
        active.early_relay_outcomes.remove(child_request_id);
    }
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

/// Finishes `request` immediately when no child tasks or child relays exist (or on failure/stop, cascade-stopping
/// children and relays), or parks `request` until all derived child tasks and child relays reach terminal states.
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
        child_relays_to_cancel: Vec<String>,
        main_reply: Result<String>,
        cancelled: bool,
    }

    enum Step {
        Immediate(Box<Immediate>),
        CheckBox { request_id: String, owner_bot: String, has_subtasks: bool },
    }

    let step = {
        let mut inner = hub.work.request_wait.inner.locked();
        let active = inner.active.remove(actor_id);
        match active {
            Some(active) if active.cancelled => {
                let child_ids = (!active.children.is_empty())
                    .then(|| (active.owner_bot, active.children.into_iter().map(|c| c.task_id).collect()));
                let child_relays = active.child_relays.into_iter().map(|r| r.request_id).collect();
                Step::Immediate(Box::new(Immediate {
                    request,
                    child_ids_to_stop: child_ids,
                    child_relays_to_cancel: child_relays,
                    main_reply: Err(no_reply::stopped()),
                    cancelled: true,
                }))
            }
            Some(active) if !active.children.is_empty() || !active.child_relays.is_empty() => {
                if stopped || main_reply.is_err() {
                    let child_ids = (!active.children.is_empty())
                        .then(|| (active.owner_bot, active.children.into_iter().map(|c| c.task_id).collect()));
                    let child_relays = active.child_relays.into_iter().map(|r| r.request_id).collect();
                    Step::Immediate(Box::new(Immediate {
                        request,
                        child_ids_to_stop: child_ids,
                        child_relays_to_cancel: child_relays,
                        main_reply,
                        cancelled: stopped,
                    }))
                } else {
                    let main_text = main_reply.unwrap_or_default();
                    let request_id = active.request_id;
                    let owner_bot = active.owner_bot;
                    let has_subtasks = !active.children.is_empty();
                    // Transition atomically into `pending` before releasing the lock so any concurrent
                    // `on_child_terminal` / `on_child_relay_terminal` sees the waiter with zero gap.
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
                            child_relays: active.child_relays,
                            relay_outcomes: active.early_relay_outcomes,
                            heartbeat_abort: None,
                        },
                    );
                    Step::CheckBox { request_id, owner_bot, has_subtasks }
                }
            }
            _ => Step::Immediate(Box::new(Immediate {
                request,
                child_ids_to_stop: None,
                child_relays_to_cancel: Vec::new(),
                main_reply,
                cancelled: stopped,
            })),
        }
    };

    match step {
        Step::Immediate(done) => {
            if !done.child_relays_to_cancel.is_empty() {
                relay::cascade_cancel_children(hub, &done.child_relays_to_cancel);
            }
            if let Some((owner_bot, child_ids)) = done.child_ids_to_stop {
                stop_children(hub, &owner_bot, &child_ids);
            }
            done.request.complete_outcome(done.main_reply, done.cancelled);
        }
        Step::CheckBox { request_id, owner_bot, has_subtasks } => {
            settle_or_arm_parked(hub, &request_id, &owner_bot, has_subtasks);
        }
    }
}

/// Reconciles a freshly parked `PendingRequest` against current box state, either completing it if all
/// children and relays already terminated or arming periodic W6-2A heartbeats and dispatching the owner's box.
fn settle_or_arm_parked(hub: &Arc<Hub>, request_id: &str, owner_bot: &str, has_subtasks: bool) {
    let box_tasks = if has_subtasks { tasks::load(&hub.store, owner_bot) } else { Vec::new() };
    let missing_relays: Vec<(String, String)> = {
        let inner = hub.work.request_wait.inner.locked();
        inner
            .pending
            .get(request_id)
            .map(|p| {
                p.child_relays
                    .iter()
                    .filter(|r| !p.relay_outcomes.contains_key(&r.request_id))
                    .map(|r| (r.request_id.clone(), r.target_name.clone()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let ended_relays: Vec<(String, String, RequestStatus)> = missing_relays
        .into_iter()
        .filter_map(|(id, name)| {
            hub.team
                .relay_tracker()
                .ended_status(&id)
                .filter(|status| matches!(status, RequestStatus::Failed | RequestStatus::Cancelled))
                .map(|status| (id, name, status))
        })
        .collect();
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
        for (relay_id, target_name, status) in ended_relays {
            if matches!(status, RequestStatus::Completed) {
                continue;
            }
            p.relay_outcomes.entry(relay_id).or_insert_with(|| RelayChildOutcome {
                target_name,
                status,
                outcome: Err(match status {
                    RequestStatus::Cancelled => "Relayed request was cancelled before finishing.".to_owned(),
                    _ => "Relayed request ended before completing.".to_owned(),
                }),
            });
        }
        if all_children_terminal(p) {
            if let Some(done) = inner.pending.remove(request_id) {
                let text = aggregate_reply_with_relays(
                    &done.main_reply,
                    &done.children,
                    &done.outcomes,
                    &done.child_relays,
                    &done.relay_outcomes,
                );
                completed = Some((done, text));
            }
        } else if let Some(hb) = p.request.as_ref().and_then(BotRequest::heartbeat_handle) {
            initial_hb = Some(hb.clone());
            p.heartbeat_abort = spawn_heartbeat_task(hub, request_id, hb, interval);
        }
    }

    if let Some((mut done, text)) = completed {
        if let Some(req) = done.request.take() {
            req.complete_outcome(Ok(text), false);
        }
        return;
    }

    if let Some(hb) = initial_hb {
        hb.send(3);
    }
    if has_subtasks {
        super::dispatch(hub, owner_bot);
    }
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
        && p.child_relays.iter().all(|r| p.relay_outcomes.contains_key(&r.request_id))
}

/// Records a derived child task reaching a terminal state (`Done` / `Failed` / `Stopped`) and completes
/// the parent `BotRequest` once all derived children and child relays have finished.
pub(super) fn on_child_terminal(hub: &Hub, request_id: &str, task: &Task) {
    record_child_outcome(hub, request_id, &task.id, outcome_from_task(task));
}

/// Records a derived child relay `message_bot` request reaching a terminal state and completes the parent
/// `BotRequest` once all derived subtasks and child relays have finished.
pub(crate) fn on_child_relay_terminal(
    hub: &Hub,
    parent_request_id: &str,
    child_request_id: &str,
    target_name: &str,
    status: RequestStatus,
    outcome: std::result::Result<String, String>,
) {
    let entry = RelayChildOutcome { target_name: target_name.to_owned(), status, outcome };
    let completed: Option<(PendingRequest, String)> = {
        let mut inner = hub.work.request_wait.inner.locked();
        if let Some(p) = inner.pending.get_mut(parent_request_id) {
            p.relay_outcomes.insert(child_request_id.to_owned(), entry);
            if all_children_terminal(p) {
                inner.pending.remove(parent_request_id).map(|done| {
                    let text = aggregate_reply_with_relays(
                        &done.main_reply,
                        &done.children,
                        &done.outcomes,
                        &done.child_relays,
                        &done.relay_outcomes,
                    );
                    (done, text)
                })
            } else {
                None
            }
        } else {
            if let Some(active) = inner.active.values_mut().find(|a| a.request_id == parent_request_id && !a.cancelled)
            {
                active.early_relay_outcomes.insert(child_request_id.to_owned(), entry);
            }
            None
        }
    };

    if let Some((mut done, text)) = completed
        && let Some(req) = done.request.take()
    {
        req.complete_outcome(Ok(text), false);
    }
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
                    let text = aggregate_reply_with_relays(
                        &done.main_reply,
                        &done.children,
                        &done.outcomes,
                        &done.child_relays,
                        &done.relay_outcomes,
                    );
                    (done, text)
                })
            } else {
                None
            }
        } else {
            if let Some(active) = inner.active.values_mut().find(|a| a.request_id == request_id && !a.cancelled) {
                active.early_outcomes.insert(task_id.to_owned(), outcome);
            }
            None
        }
    };

    if let Some((mut done, text)) = completed
        && let Some(req) = done.request.take()
    {
        req.complete_outcome(Ok(text), false);
    }
}

#[derive(Default)]
pub(crate) struct CancelExtract {
    pub(crate) owner_bot: Option<String>,
    pub(crate) child_tasks: Vec<String>,
    pub(crate) child_relays: Vec<String>,
    pub(crate) parked_request: Option<BotRequest>,
}

/// Atomically extracts a parked or active `BotRequest` and its child tasks/relays for cancellation,
/// preventing any concurrent child completion callback from completing the parent as `Completed`.
pub(crate) fn extract_for_cancel(hub: &Hub, request_id: &str) -> CancelExtract {
    let mut inner = hub.work.request_wait.inner.locked();
    if let Some(mut parked) = inner.pending.remove(request_id) {
        let child_tasks = parked.children.iter().map(|c| c.task_id.clone()).collect();
        let child_relays = parked.child_relays.iter().map(|r| r.request_id.clone()).collect();
        let owner_bot = Some(parked.owner_bot.clone());
        let parked_request = parked.request.take();
        return CancelExtract { owner_bot, child_tasks, child_relays, parked_request };
    }
    if let Some(active) = inner.active.values_mut().find(|a| a.request_id == request_id) {
        active.cancelled = true;
        return CancelExtract {
            owner_bot: Some(active.owner_bot.clone()),
            child_tasks: active.children.drain(..).map(|c| c.task_id).collect(),
            child_relays: active.child_relays.drain(..).map(|r| r.request_id).collect(),
            parked_request: None,
        };
    }
    CancelExtract::default()
}

pub(crate) fn stop_children_for(hub: &Arc<Hub>, owner_bot: &str, child_ids: &[String]) {
    stop_children(hub, owner_bot, child_ids);
}

/// Cancels a parked (or active-turn) `BotRequest` by `request_id`, cascade-cancels any derived child
/// relays, and cascade-stops its derived subtasks.
///
/// Returns `true` if a parked `PendingRequest` was settled here; returns `false` if not parked (still
/// cascade-stopping any children/relays already recorded on an active turn so caller stops the parent turn/task).
pub(crate) fn cancel_request(hub: &Arc<Hub>, request_id: &str) -> bool {
    relay::cascade_cancel_request(hub, request_id)
}

/// Cancels all parked requests owned by `owner_bot` and cascade-stops their children and child relays
/// (used by `stopWork` all).
pub(crate) fn cancel_for_owner(hub: &Arc<Hub>, owner_bot: &str) {
    let (removed_pending, active_children, active_relays) = {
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
        let mut active_relays = Vec::new();
        for a in inner.active.values_mut().filter(|a| a.owner_bot == owner_bot) {
            a.cancelled = true;
            active_kids.extend(a.children.drain(..).map(|c| c.task_id));
            active_relays.extend(a.child_relays.drain(..).map(|r| r.request_id));
        }
        (removed, active_kids, active_relays)
    };

    if !active_relays.is_empty() {
        relay::cascade_cancel_children(hub, &active_relays);
    }
    if !active_children.is_empty() {
        stop_children(hub, owner_bot, &active_children);
    }
    for mut done in removed_pending {
        let relay_ids: Vec<String> = done.child_relays.iter().map(|r| r.request_id.clone()).collect();
        if !relay_ids.is_empty() {
            relay::cascade_cancel_children(hub, &relay_ids);
        }
        let child_ids: Vec<String> = done.children.iter().map(|c| c.task_id.clone()).collect();
        stop_children(hub, &done.owner_bot, &child_ids);
        if let Some(req) = done.request.take() {
            req.complete_outcome(Err(no_reply::stopped()), true);
        }
    }
}

/// Cancels all parked requests owned by a deleted bot (`work::forget`) using `&Hub`.
pub(crate) fn forget_owner(hub: &Hub, owner_bot: &str) {
    let (removed, active_relays) = {
        let mut inner = hub.work.request_wait.inner.locked();
        let mut active_relays = Vec::new();
        inner.active.retain(|_, a| {
            if a.owner_bot == owner_bot {
                active_relays.extend(a.child_relays.iter().map(|r| r.request_id.clone()));
                false
            } else {
                true
            }
        });
        let ids: Vec<String> =
            inner.pending.iter().filter(|(_, p)| p.owner_bot == owner_bot).map(|(id, _)| id.clone()).collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(p) = inner.pending.remove(&id) {
                out.push(p);
            }
        }
        (out, active_relays)
    };
    if !active_relays.is_empty() {
        relay::cascade_cancel_children_via_hub(hub, &active_relays);
    }
    for mut done in removed {
        let relay_ids: Vec<String> = done.child_relays.iter().map(|r| r.request_id.clone()).collect();
        if !relay_ids.is_empty() {
            relay::cascade_cancel_children_via_hub(hub, &relay_ids);
        }
        if let Some(req) = done.request.take() {
            req.complete_outcome(Err(no_reply::stopped()), true);
        }
    }
}

/// Cancels active/parked state for an unstarted or start-failed turn on `actor_id` and stops any children/relays.
pub(crate) fn abandon_turn_and_stop_children(hub: &Arc<Hub>, actor_id: &str) {
    let removed = hub.work.request_wait.inner.locked().active.remove(actor_id);
    if let Some(active) = removed {
        if !active.child_relays.is_empty() {
            let relay_ids: Vec<String> = active.child_relays.into_iter().map(|r| r.request_id).collect();
            relay::cascade_cancel_children(hub, &relay_ids);
        }
        if !active.children.is_empty() {
            let child_ids: Vec<String> = active.children.into_iter().map(|c| c.task_id).collect();
            stop_children(hub, &active.owner_bot, &child_ids);
        }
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

    if let Some(active) = active {
        if !active.child_relays.is_empty() {
            let relay_ids: Vec<String> = active.child_relays.into_iter().map(|r| r.request_id).collect();
            relay::cascade_cancel_children(hub, &relay_ids);
        }
        if !active.children.is_empty() {
            let child_ids: Vec<String> = active.children.into_iter().map(|c| c.task_id).collect();
            stop_children(hub, &active.owner_bot, &child_ids);
        }
    }

    for mut done in pending_to_finish {
        let relay_ids: Vec<String> = done.child_relays.iter().map(|r| r.request_id.clone()).collect();
        if !relay_ids.is_empty() {
            relay::cascade_cancel_children(hub, &relay_ids);
        }
        let child_ids: Vec<String> = done.children.iter().map(|c| c.task_id.clone()).collect();
        stop_children(hub, &done.owner_bot, &child_ids);
        if let Some(req) = done.request.take() {
            req.complete_outcome(Err(anyhow::anyhow!("recipient shut down")), true);
        }
    }
}

/// Cancels any active or parked requests triggered by a direct-actor Stop (`Actor::stop` on `groupchat-...`).
pub(crate) fn cancel_direct_actor(hub: &Arc<Hub>, direct_actor_id: &str) {
    let (removed, active_children, active_relays) = {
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
        let active = inner.active.get_mut(direct_actor_id).map(|a| {
            a.cancelled = true;
            (
                a.owner_bot.clone(),
                a.children.drain(..).map(|c| c.task_id).collect::<Vec<_>>(),
                a.child_relays.drain(..).map(|r| r.request_id).collect::<Vec<_>>(),
            )
        });
        match active {
            Some((owner, kids, relays)) => (out, Some((owner, kids)), relays),
            None => (out, None, Vec::new()),
        }
    };
    if !active_relays.is_empty() {
        relay::cascade_cancel_children(hub, &active_relays);
    }
    if let Some((owner_bot, child_ids)) = active_children
        && !child_ids.is_empty()
    {
        stop_children(hub, &owner_bot, &child_ids);
    }
    for mut done in removed {
        let relay_ids: Vec<String> = done.child_relays.iter().map(|r| r.request_id.clone()).collect();
        if !relay_ids.is_empty() {
            relay::cascade_cancel_children(hub, &relay_ids);
        }
        let child_ids: Vec<String> = done.children.iter().map(|c| c.task_id.clone()).collect();
        stop_children(hub, &done.owner_bot, &child_ids);
        if let Some(req) = done.request.take() {
            req.complete_outcome(Err(no_reply::stopped()), true);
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
#[cfg(test)]
pub(crate) fn aggregate_reply(
    main_reply: &str,
    children: &[ChildSpec],
    outcomes: &HashMap<String, ChildOutcome>,
) -> String {
    aggregate_reply_with_relays(main_reply, children, outcomes, &[], &HashMap::new())
}

/// Formats the main-turn reply together with derived subtasks and relayed bot replies, bounded by `MAX_REPLY_BYTES`.
pub(crate) fn aggregate_reply_with_relays(
    main_reply: &str,
    children: &[ChildSpec],
    outcomes: &HashMap<String, ChildOutcome>,
    child_relays: &[RelayChildSpec],
    relay_outcomes: &HashMap<String, RelayChildOutcome>,
) -> String {
    let mut out = String::new();
    let main_trimmed = main_reply.trim();
    if !main_trimmed.is_empty() {
        out.push_str(main_trimmed);
        out.push_str("\n\n");
    }
    if !children.is_empty() {
        out.push_str("[Subtask results]\n");
        for spec in children {
            append_child(&mut out, spec, outcomes);
        }
    }
    if !child_relays.is_empty() {
        if !children.is_empty() {
            out.push('\n');
        }
        out.push_str("[Relayed bot replies]\n");
        for spec in child_relays {
            append_relay(&mut out, spec, relay_outcomes);
        }
    }
    codync_agent::acp::truncate(out.trim_end(), MAX_REPLY_BYTES)
}

fn append_relay(out: &mut String, spec: &RelayChildSpec, outcomes: &HashMap<String, RelayChildOutcome>) {
    let entry = outcomes.get(&spec.request_id);
    let target_name = entry.map_or(spec.target_name.as_str(), |o| o.target_name.as_str());
    let status = match entry.map(|o| o.status) {
        Some(RequestStatus::Completed) => "completed",
        Some(RequestStatus::Failed) => "failed",
        Some(RequestStatus::Cancelled) => "cancelled",
        _ => "ended",
    };
    let raw_summary = match entry.map(|o| &o.outcome) {
        Some(Ok(text)) if !text.trim().is_empty() => text.trim(),
        Some(Ok(_)) => "Completed.",
        Some(Err(why)) if !why.trim().is_empty() => why.trim(),
        Some(Err(_)) | None => "Ended without a reply.",
    };
    let summary = codync_agent::acp::truncate(raw_summary, PER_CHILD_RESULT_BYTES);
    let _ = writeln!(out, "- {target_name} ({}) [{status}]:", spec.request_id);
    for line in summary.lines() {
        let _ = writeln!(out, "  {line}");
    }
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
        super::super::pick_up(&hub, "owner-s", &std::collections::HashSet::new()).unwrap();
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

    #[tokio::test]
    async fn parked_request_aggregates_child_relay_reply_and_cascade_cancel_prevents_completed() {
        let hub = crate::chat::calls::context::tests::hub();
        let owner: BotConfig = serde_json::from_value(json!({
            "id": "owner-r1",
            "name": "OwnerR1",
            "backend": "claude",
            "cwd": "/tmp"
        }))
        .unwrap();
        hub.store.save_bot(&owner).unwrap();
        let mut sender_rx = hub.attach_bot_for_test("sender-r1");
        let notice = hub
            .store
            .insert_entry(
                &crate::store::Lane::main("sender-r1"),
                crate::store::EntryKind::Notice,
                1,
                &json!({"heading": "Messaged OwnerR1", "delegationId": "req-parent-1", "status": "sent"}),
            )
            .unwrap();
        let req = BotRequest::test_local_request(&hub, "req-parent-1", "sender-r1", &notice.id, "Check", Access::Allow);
        begin_turn(&hub, "thread-r1", "owner-r1", "req-parent-1", Access::Allow);
        assert!(record_child_relay_for_request(&hub, "thread-r1", "req-parent-1", "req-child-1", "BotC"));
        assert!(has_children_for_actor(&hub, "thread-r1"));

        finish_or_park(&hub, "thread-r1", None, req, Ok("Delegated to BotC.".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 1);

        on_child_relay_terminal(
            &hub,
            "req-parent-1",
            "req-child-1",
            "BotC",
            RequestStatus::Completed,
            Ok("BotC verified auth".into()),
        );
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
        match sender_rx.try_recv().expect("sender receives aggregated BotReply") {
            crate::agent::bot::Cmd::BotReply(reply) => {
                let text = reply.outcome().expect("completed");
                assert!(text.contains("Delegated to BotC."), "{text}");
                assert!(text.contains("[Relayed bot replies]"), "{text}");
                assert!(text.contains("BotC (req-child-1) [completed]:"), "{text}");
                assert!(text.contains("BotC verified auth"), "{text}");
            }
            _other => panic!("expected Cmd::BotReply"),
        }

        // Now test cascade cancel on a second parked relay: late child completion must NOT turn parent into Completed.
        let notice2 = hub
            .store
            .insert_entry(
                &crate::store::Lane::main("sender-r1"),
                crate::store::EntryKind::Notice,
                2,
                &json!({"heading": "Messaged OwnerR1", "delegationId": "req-parent-2", "status": "sent"}),
            )
            .unwrap();
        let req2 =
            BotRequest::test_local_request(&hub, "req-parent-2", "sender-r1", &notice2.id, "Check 2", Access::Allow);
        begin_turn(&hub, "thread-r2", "owner-r1", "req-parent-2", Access::Allow);
        assert!(record_child_relay_for_request(&hub, "thread-r2", "req-parent-2", "req-child-2", "BotC"));
        finish_or_park(&hub, "thread-r2", None, req2, Ok("Waiting on BotC".into()), false);
        assert!(cancel_request(&hub, "req-parent-2"));
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
        on_child_relay_terminal(
            &hub,
            "req-parent-2",
            "req-child-2",
            "BotC",
            RequestStatus::Completed,
            Ok("Too late".into()),
        );
        assert_eq!(hub.store.entry(&notice2.id).unwrap().data["status"], "cancelled");
        match sender_rx.try_recv().expect("sender receives Cancelled BotReply") {
            crate::agent::bot::Cmd::BotReply(reply) => {
                assert_eq!(reply.request_id(), "req-parent-2");
                assert!(reply.outcome().is_err());
            }
            _other => panic!("expected Cmd::BotReply"),
        }
        assert!(sender_rx.try_recv().is_err(), "late child completion must not emit extra reply");
    }

    #[tokio::test]
    async fn fast_child_relay_completion_before_and_during_park_preserves_real_reply() {
        let hub = crate::chat::calls::context::tests::hub();
        let owner: BotConfig = serde_json::from_value(json!({
            "id": "owner-h1",
            "name": "OwnerH1",
            "backend": "claude",
            "cwd": "/tmp"
        }))
        .unwrap();
        hub.store.save_bot(&owner).unwrap();
        let mut sender_rx = hub.attach_bot_for_test("sender-h1");

        // Subcase A: fast child finishes before finish_or_park (outcome + mark_ended).
        let notice_a = hub
            .store
            .insert_entry(
                &crate::store::Lane::main("sender-h1"),
                crate::store::EntryKind::Notice,
                1,
                &json!({"heading": "Messaged OwnerH1", "delegationId": "req-h1-a", "status": "sent"}),
            )
            .unwrap();
        let req_a =
            BotRequest::test_local_request(&hub, "req-h1-a", "sender-h1", &notice_a.id, "Check A", Access::Allow);
        begin_turn(&hub, "thread-h1-a", "owner-h1", "req-h1-a", Access::Allow);
        assert!(record_child_relay_for_request(&hub, "thread-h1-a", "req-h1-a", "child-h1-a", "BotC"));
        hub.team.relay_tracker().register_request(
            "child-h1-a",
            "owner-h1",
            relay::TrackedTarget::Local { bot_id: "bot-c".into() },
            Some("req-h1-a"),
        );
        on_child_relay_terminal(
            &hub,
            "req-h1-a",
            "child-h1-a",
            "BotC",
            RequestStatus::Completed,
            Ok("FAST_CHILD_REPLY".into()),
        );
        hub.team.relay_tracker().mark_ended("child-h1-a", RequestStatus::Completed);
        finish_or_park(&hub, "thread-h1-a", None, req_a, Ok("Main A".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
        match sender_rx.try_recv().expect("sender receives fast BotReply") {
            crate::agent::bot::Cmd::BotReply(reply) => {
                let text = reply.outcome().expect("completed");
                assert!(text.contains("FAST_CHILD_REPLY"), "{text}");
                assert!(!text.contains("Relayed request ended before completing"), "{text}");
            }
            _other => panic!("expected Cmd::BotReply"),
        }

        // Subcase B: TOCTOU window where mark_ended(..., Completed) ran before on_child_relay_terminal.
        let notice_b = hub
            .store
            .insert_entry(
                &crate::store::Lane::main("sender-h1"),
                crate::store::EntryKind::Notice,
                2,
                &json!({"heading": "Messaged OwnerH1", "delegationId": "req-h1-b", "status": "sent"}),
            )
            .unwrap();
        let req_b =
            BotRequest::test_local_request(&hub, "req-h1-b", "sender-h1", &notice_b.id, "Check B", Access::Allow);
        begin_turn(&hub, "thread-h1-b", "owner-h1", "req-h1-b", Access::Allow);
        assert!(record_child_relay_for_request(&hub, "thread-h1-b", "req-h1-b", "child-h1-b", "BotC"));
        hub.team.relay_tracker().register_request(
            "child-h1-b",
            "owner-h1",
            relay::TrackedTarget::Local { bot_id: "bot-c".into() },
            Some("req-h1-b"),
        );
        hub.team.relay_tracker().mark_ended("child-h1-b", RequestStatus::Completed);
        finish_or_park(&hub, "thread-h1-b", None, req_b, Ok("Main B".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 1, "must stay parked until real outcome arrives");
        assert!(sender_rx.try_recv().is_err(), "must not fabricate synthetic error for Completed");

        on_child_relay_terminal(
            &hub,
            "req-h1-b",
            "child-h1-b",
            "BotC",
            RequestStatus::Completed,
            Ok("REAL_TOCTOU_REPLY".into()),
        );
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
        match sender_rx.try_recv().expect("sender receives real BotReply") {
            crate::agent::bot::Cmd::BotReply(reply) => {
                let text = reply.outcome().expect("completed");
                assert!(text.contains("REAL_TOCTOU_REPLY"), "{text}");
                assert!(!text.contains("Relayed request ended before completing"), "{text}");
            }
            _other => panic!("expected Cmd::BotReply"),
        }

        // Subcase C: missing outcome for Failed/Cancelled still settles with fallback error.
        let notice_c = hub
            .store
            .insert_entry(
                &crate::store::Lane::main("sender-h1"),
                crate::store::EntryKind::Notice,
                3,
                &json!({"heading": "Messaged OwnerH1", "delegationId": "req-h1-c", "status": "sent"}),
            )
            .unwrap();
        let req_c =
            BotRequest::test_local_request(&hub, "req-h1-c", "sender-h1", &notice_c.id, "Check C", Access::Allow);
        begin_turn(&hub, "thread-h1-c", "owner-h1", "req-h1-c", Access::Allow);
        assert!(record_child_relay_for_request(&hub, "thread-h1-c", "req-h1-c", "child-h1-c", "BotC"));
        hub.team.relay_tracker().register_request(
            "child-h1-c",
            "owner-h1",
            relay::TrackedTarget::Local { bot_id: "bot-c".into() },
            Some("req-h1-c"),
        );
        hub.team.relay_tracker().mark_ended("child-h1-c", RequestStatus::Failed);
        finish_or_park(&hub, "thread-h1-c", None, req_c, Ok("Main C".into()), false);
        assert_eq!(hub.work.request_wait.pending_count_for_test(), 0);
        match sender_rx.try_recv().expect("sender receives fallback Failed outcome") {
            crate::agent::bot::Cmd::BotReply(reply) => {
                let text = reply.outcome().expect("aggregated reply");
                assert!(text.contains("Relayed request ended before completing."), "{text}");
            }
            _other => panic!("expected Cmd::BotReply"),
        }
    }
}
