//! Host-level liveness supervisor for working task threads.
//!
//! Distinct from [`super::watch`] (which gently wakes the parent bot to inspect quiet/looping
//! threads), this module detects genuinely wedged `Working` threads with monotonic + wall-clock
//! sleep compensation and performs a single-flight, stop-before-requeue recovery so two threads
//! never work the same task concurrently.

use super::dispatch::{self, ThreadState};
use super::{Failure, Outcome, Status, close, end_claimed, tasks};
use crate::LockExt;
use crate::agent::bot::Cmd;
use crate::hub::{BotStatus, Hub};
use crate::store::{Entry, EntryKind, Store, now_ms};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_mins(1);
const QUIET_MAX: Duration = Duration::from_hours(1);
const HARD_STALE_MAX: Duration = Duration::from_mins(80);
const STARTUP_MAX: Duration = Duration::from_mins(10);
const STOP_GRACE: Duration = Duration::from_secs(10);
const RECENT_ENTRIES: i64 = 50;

pub(super) const STALE_LOST: &str = "its agent stopped responding";
pub(super) const STALE_NEVER_STARTED: &str = "its agent did not start in time";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StaleReason {
    Quiet,
    HardStale,
    NeverStarted,
}

#[derive(Clone, Copy, Debug)]
struct Thresholds {
    quiet: Duration,
    hard_stale: Duration,
    startup: Duration,
    stop_grace: Duration,
}

impl Thresholds {
    fn from_env() -> Self {
        Self {
            quiet: env_secs("CODYNC_LIVENESS_QUIET_SECS", QUIET_MAX),
            hard_stale: env_secs("CODYNC_LIVENESS_HARD_SECS", HARD_STALE_MAX),
            startup: env_secs("CODYNC_LIVENESS_STARTUP_SECS", STARTUP_MAX),
            stop_grace: env_secs("CODYNC_LIVENESS_STOP_SECS", STOP_GRACE),
        }
    }
}

fn env_secs(name: &str, default: Duration) -> Duration {
    std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok()).filter(|&s| s > 0).map_or(default, Duration::from_secs)
}

#[derive(Clone, Debug)]
struct Probe {
    turn_started_at: i64,
    turn_started_mono: Instant,
    last_entry_stamp: i64,
    last_activity: Instant,
    active_tool_id: Option<String>,
    active_tool_stamp: i64,
    active_tool_since: Option<Instant>,
}

#[derive(Default)]
pub(super) struct State {
    probes: HashMap<String, Probe>,
    in_reclaim: HashSet<String>,
    reclaiming: HashSet<String>,
}

pub(super) fn is_reclaiming(hub: &Hub, thread: &str) -> bool {
    hub.work.liveness.locked().reclaiming.contains(thread)
}

enum HardMode {
    On,
    Shadow,
    Off,
}

fn hard_mode(store: &Store) -> HardMode {
    match store.kv_get("liveness.hard").as_deref() {
        Some("off") => HardMode::Off,
        Some("shadow") => HardMode::Shadow,
        _ => HardMode::On,
    }
}

/// Starts the background liveness supervisor loop.
pub fn start(hub: &Arc<Hub>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    let every = env_secs("CODYNC_LIVENESS_EVERY_SECS", EVERY);
    let hub = Arc::downgrade(hub);
    runtime.spawn(async move {
        let mut last_wall = now_ms();
        loop {
            tokio::time::sleep(every).await;
            let Some(hub) = hub.upgrade() else { return };
            let now_wall = now_ms();
            let slept = crate::watchdog::slept(last_wall, now_wall, every);
            last_wall = now_wall;
            let thresholds = Thresholds::from_env();
            scan_with(&hub, Instant::now(), now_wall, slept, thresholds).await;
        }
    });
}

struct ReclaimGuard {
    hub: Arc<Hub>,
    thread: String,
}

impl Drop for ReclaimGuard {
    fn drop(&mut self) {
        let mut state = self.hub.work.liveness.locked();
        state.reclaiming.remove(&self.thread);
        state.in_reclaim.remove(&self.thread);
    }
}

fn seed_instant(now_mono: Instant, now_wall: i64, stamp: i64) -> Instant {
    let elapsed_ms = u64::try_from((now_wall - stamp).max(0)).unwrap_or(0);
    now_mono.checked_sub(Duration::from_millis(elapsed_ms)).unwrap_or(now_mono)
}

fn stale_reason(
    now: Instant,
    probe: &Probe,
    waiting_since: Option<Instant>,
    thresholds: &Thresholds,
) -> Option<StaleReason> {
    if let Some(since) = waiting_since {
        return (now.saturating_duration_since(since) >= thresholds.hard_stale).then_some(StaleReason::HardStale);
    }
    if now.saturating_duration_since(probe.turn_started_mono) >= thresholds.hard_stale {
        Some(StaleReason::HardStale)
    } else if probe.active_tool_since.is_none()
        && now.saturating_duration_since(probe.last_activity) >= thresholds.quiet
    {
        Some(StaleReason::Quiet)
    } else {
        None
    }
}

fn never_started_stale(
    began: bool,
    started_at: Option<i64>,
    progressed: bool,
    now_wall: i64,
    thresholds: &Thresholds,
) -> bool {
    if began || progressed {
        return false;
    }
    let Some(started_at) = started_at else {
        return false;
    };
    let elapsed = Duration::from_millis(u64::try_from((now_wall - started_at).max(0)).unwrap_or(0));
    elapsed >= thresholds.startup
}

/// Whether `entries` carry work the agent did since `since`: its own message, thought, tool call or plan. The host's
/// own entries (the task brief it hands the thread, the user's words it passes on) are not progress: a task whose agent
/// never started still times out with its brief in the thread.
fn agent_progressed(entries: &[Entry], since: i64) -> bool {
    entries.iter().any(|e| e.updated_at >= since && matches!(e.kind.as_str(), "agent" | "thought" | "tool" | "plan"))
}

async fn scan_with(hub: &Arc<Hub>, now_mono: Instant, now_wall: i64, slept: bool, thresholds: Thresholds) {
    super::reconcile::run(hub);
    if slept {
        let mut state = hub.work.liveness.locked();
        for probe in state.probes.values_mut() {
            probe.last_activity = now_mono;
            probe.turn_started_mono = now_mono;
            if probe.active_tool_since.is_some() {
                probe.active_tool_since = Some(now_mono);
            }
        }
        return;
    }

    let mode = hard_mode(&hub.store);
    if matches!(mode, HardMode::Off) {
        return;
    }

    let mut active_threads = HashSet::new();
    let mut candidates: Vec<(String, String, StaleReason)> = Vec::new();

    for bot in tasks::bots(&hub.store) {
        let Some(_) = hub.store.bot(&bot).ok().flatten().filter(|row| !row.deleted) else {
            continue;
        };
        for task in tasks::load(&hub.store, &bot) {
            if task.status != Status::Working {
                continue;
            }
            let Some(thread) = task.thread.clone() else {
                continue;
            };
            active_threads.insert(thread.clone());
            let rt = hub.runtime(&thread);
            let started_at = task.started_at.or(rt.started_at);
            if !matches!(rt.status, BotStatus::Working | BotStatus::NeedsYou) {
                let progressed = started_at.is_some_and(|started| {
                    hub.store
                        .history(&thread, i64::MAX, RECENT_ENTRIES)
                        .is_ok_and(|entries| agent_progressed(&entries, started))
                });
                if never_started_stale(task.began, started_at, progressed, now_wall, &thresholds) {
                    hub.work.liveness.locked().probes.remove(&thread);
                    candidates.push((bot.clone(), thread, StaleReason::NeverStarted));
                    continue;
                }
                hub.work.liveness.locked().probes.remove(&thread);
                continue;
            }
            let turn_started_at = rt.started_at.or(task.started_at).unwrap_or(now_wall);
            let open_cards = hub.store.open_cards(&bot, &thread).unwrap_or_default();
            if tasks::asks_user(hub, &task) || !open_cards.is_empty() {
                let held_at = open_cards.iter().map(|card| card.created_at).min().unwrap_or(turn_started_at);
                let held_since = seed_instant(now_mono, now_wall, held_at);
                let stale = {
                    let mut state = hub.work.liveness.locked();
                    let fresh = !state.probes.contains_key(&thread);
                    if fresh {
                        state.probes.insert(
                            thread.clone(),
                            Probe {
                                turn_started_at,
                                turn_started_mono: seed_instant(now_mono, now_wall, turn_started_at),
                                last_entry_stamp: held_at,
                                last_activity: held_since,
                                active_tool_id: None,
                                active_tool_stamp: 0,
                                active_tool_since: None,
                            },
                        );
                    }
                    let probe = state.probes.get(&thread).expect("probe made above");
                    (!fresh).then(|| stale_reason(now_mono, probe, Some(held_since), &thresholds)).flatten()
                };
                if let Some(reason) = stale {
                    candidates.push((bot.clone(), thread, reason));
                }
                continue;
            }
            let entries = match hub.store.history(&thread, i64::MAX, RECENT_ENTRIES) {
                Ok(entries) => entries,
                Err(error) => {
                    tracing::warn!(thread, error = format!("{error:#}"), "liveness failed reading thread history");
                    continue;
                }
            };
            let latest_entry_ts = entries
                .iter()
                .filter(|e| e.updated_at >= turn_started_at)
                .map(|e| e.updated_at)
                .max()
                .unwrap_or(turn_started_at);
            let active_tool = entries
                .iter()
                .rev()
                .find(|e| {
                    e.updated_at >= turn_started_at
                        && e.kind == EntryKind::Tool.as_str()
                        && matches!(e.data["status"].as_str(), Some("pending" | "in_progress"))
                })
                .map(|e| (e.id.clone(), e.updated_at));

            if never_started_stale(
                task.began,
                started_at,
                agent_progressed(&entries, turn_started_at) || active_tool.is_some(),
                now_wall,
                &thresholds,
            ) {
                hub.work.liveness.locked().probes.remove(&thread);
                candidates.push((bot.clone(), thread, StaleReason::NeverStarted));
                continue;
            }

            let stale = {
                let mut state = hub.work.liveness.locked();
                let probe = match state.probes.get_mut(&thread) {
                    Some(existing) if existing.turn_started_at == turn_started_at => {
                        if latest_entry_ts > existing.last_entry_stamp {
                            existing.last_entry_stamp = latest_entry_ts;
                            existing.last_activity = now_mono;
                        }
                        if let Some((tool_id, tool_ts)) = &active_tool {
                            if existing.active_tool_id.as_deref() != Some(tool_id.as_str())
                                || *tool_ts > existing.active_tool_stamp
                            {
                                existing.active_tool_id = Some(tool_id.clone());
                                existing.active_tool_stamp = *tool_ts;
                                existing.active_tool_since = Some(now_mono);
                            }
                        } else {
                            existing.active_tool_id = None;
                            existing.active_tool_stamp = 0;
                            existing.active_tool_since = None;
                        }
                        existing
                    }
                    _ => {
                        let inserted = Probe {
                            turn_started_at,
                            turn_started_mono: seed_instant(now_mono, now_wall, turn_started_at),
                            last_entry_stamp: latest_entry_ts,
                            last_activity: seed_instant(now_mono, now_wall, latest_entry_ts),
                            active_tool_id: active_tool.as_ref().map(|(id, _)| id.clone()),
                            active_tool_stamp: active_tool.as_ref().map_or(0, |(_, ts)| *ts),
                            active_tool_since: active_tool
                                .as_ref()
                                .map(|(_, ts)| seed_instant(now_mono, now_wall, *ts)),
                        };
                        state.probes.insert(thread.clone(), inserted);
                        state.probes.get_mut(&thread).expect("just inserted")
                    }
                };
                stale_reason(now_mono, probe, None, &thresholds)
            };

            if let Some(reason) = stale {
                candidates.push((bot.clone(), thread, reason));
            }
        }
    }

    hub.work.liveness.locked().probes.retain(|thread, _| active_threads.contains(thread));

    for (bot, thread, reason) in candidates {
        match mode {
            HardMode::Off => return,
            HardMode::Shadow => {
                tracing::warn!(bot, thread, ?reason, "liveness shadow: would reclaim stuck working thread");
            }
            HardMode::On => {
                let _ = reclaim(hub, &bot, &thread, reason, thresholds.stop_grace).await;
            }
        }
    }
}

pub(super) fn group_admin_id(hub: &Hub, group_id: &str) -> String {
    let admin = crate::api::group_meta::stored(hub, group_id).admin_id;
    if !admin.is_empty() {
        return admin;
    }
    hub.store
        .bot(group_id)
        .ok()
        .flatten()
        .and_then(|row| {
            row.config
                .members
                .into_iter()
                .find(|member| hub.store.bot(member).ok().flatten().is_some_and(|bot| bot.config.lead))
        })
        .unwrap_or_default()
}

/// A liveness failure that exhausted retries leaves structured metadata for the owning group's admin.
fn notify_group_failure(hub: &Hub, bot: &str, task: &tasks::Task, reason: &str, detail: &str) {
    let Some(group) = task.chat.group() else {
        return;
    };
    let admin = group_admin_id(hub, &group.id);
    let lane = crate::store::Lane::main(&group.id);
    let text = format!(
        "⚠️ 任务「{}」失败：{}（自动重试 {} 次，began={}）。请管理员跟进。",
        task.title, reason, task.auto_retries, task.began
    );
    let meta = task_meta(bot, task, reason, detail, &group.id, &admin, &text);
    let id = format!("liveness-failure:{}:{}:{}", bot, task.id, task.execution_round);
    if let Err(error) = hub.add_entry_once(&id, &lane, EntryKind::Notice, hub.store.max_turn(&group.id), &meta) {
        tracing::warn!(bot, task = task.id, error = format!("{error:#}"), "couldn't post liveness failure notice");
    }
}

/// A group task ended terminally because its agent couldn't run: keep the request's next owner by waking the
/// group's admin (or lead) with the failed bot, the reason and any active cooldown. Retried failures don't reach
/// here: [`super::reliability::should_retry`] sets the task aside while its budget lasts. Idempotent per task round.
pub(super) fn notify_terminal_group_failure(hub: &Hub, bot: &str, task: &tasks::Task) {
    let Some(group) = task.chat.group() else {
        return;
    };
    // The liveness supervisor already notified the admin for its own reclaims; don't wake them twice.
    if hub.store.entry(&format!("liveness-failure:{bot}:{}:{}", task.id, task.execution_round)).is_some() {
        return;
    }
    let reason = match task.failure {
        Some(Failure::Start) => "its agent could not start",
        Some(Failure::Lost) => "its agent stopped responding",
        Some(Failure::Agent) => "its agent failed after fallback",
        Some(Failure::EndedEarly) => "its agent ended its turn early",
        Some(Failure::NoReport) => "its agent gave no report",
        Some(Failure::TimedOut) => "its agent timed out",
        Some(Failure::Restart | Failure::Background) | None => "its agent couldn't finish",
    };
    let detail = task.result.as_deref().unwrap_or_default();
    let cooldown = hub
        .store
        .bot(task.thread.as_deref().unwrap_or(bot))
        .ok()
        .flatten()
        .map(|row| crate::agent::fallback::login(&row.config, 0))
        .and_then(|login| {
            crate::agent::fallback::rest::get(&hub.store, &login, now_ms()).map(|rest| {
                serde_json::json!({
                    "until": rest.until,
                    "reason": rest.reason.phrase(),
                    "failures": rest.failures,
                })
            })
        });
    let admin = group_admin_id(hub, &group.id);
    let lane = crate::store::Lane::main(&group.id);
    let cooldown_text = cooldown
        .as_ref()
        .and_then(|rest| rest["until"].as_i64())
        .map(|until| format!("，冷却至 {until}"))
        .unwrap_or_default();
    let text = format!(
        "⚠️ 群聊任务「{}」失败：{}（bot: {}，自动重试 {} 次{}）。下一负责人请接手。",
        task.title, reason, bot, task.auto_retries, cooldown_text
    );
    let mut meta = task_meta(bot, task, reason, "group_task_failed", &group.id, &admin, &text);
    let mut info = serde_json::Map::new();
    info.insert("nextOwner".into(), json!(admin));
    info.insert("bot".into(), json!(bot));
    info.insert("reason".into(), json!(reason));
    info.insert("cooldown".into(), cooldown.unwrap_or(serde_json::Value::Null));
    if !detail.is_empty() {
        info.insert("detail".into(), json!(detail));
    }
    meta["groupFailure"] = serde_json::Value::Object(info);
    let id = format!("group-failure:{}:{}:{}", bot, task.id, task.execution_round);
    if let Err(error) = hub.add_entry_once(&id, &lane, EntryKind::Notice, hub.store.max_turn(&group.id), &meta) {
        tracing::warn!(bot, task = task.id, error = format!("{error:#}"), "couldn't post group failure handoff");
    }
}

fn task_meta(
    bot: &str,
    task: &tasks::Task,
    reason: &str,
    detail: &str,
    group: &str,
    admin: &str,
    text: &str,
) -> serde_json::Value {
    let mentions: Vec<String> = (!admin.is_empty()).then(|| admin.to_owned()).into_iter().collect();
    serde_json::json!({
        "text": text,
        "style": crate::agent::bot::NoticeStyle::Error,
        "mentions": mentions,
        "livenessFailure": {
            "task": task.id,
            "title": task.title,
            "bot": bot,
            "thread": task.thread,
            "group": group,
            "admin": admin,
            "reason": detail,
            "message": reason,
            "began": task.began,
            "autoRetries": task.auto_retries,
            "startedAt": task.started_at,
            "failedAt": now_ms(),
        }
    })
}

/// Stops `thread` first and waits for its runtime to leave `Busy` before resetting/failing its task and triggering
/// [`dispatch::dispatch`]. Single-flight per `thread` to prevent double-spawning.
pub(super) async fn reclaim(
    hub: &Arc<Hub>,
    bot: &str,
    thread: &str,
    reason: StaleReason,
    stop_grace: Duration,
) -> bool {
    if matches!(hard_mode(&hub.store), HardMode::Off) {
        return false;
    }
    {
        let mut state = hub.work.liveness.locked();
        if !state.in_reclaim.insert(thread.to_owned()) {
            return false;
        }
        state.reclaiming.insert(thread.to_owned());
    }
    let _guard = ReclaimGuard { hub: hub.clone(), thread: thread.to_owned() };

    tracing::warn!(bot, thread, ?reason, "liveness reclaiming stuck working thread");

    // Step 1: Stop old turn and wait until old runtime is no longer Busy.
    if hub.has_actor(thread) {
        let _ = hub.send_cmd(thread, Cmd::Stop);
        let deadline = Instant::now() + stop_grace;
        while matches!(dispatch::thread_state(hub, thread, None), ThreadState::Busy) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if matches!(dispatch::thread_state(hub, thread, None), ThreadState::Busy) {
            tracing::warn!(bot, thread, ?reason, "stuck thread did not leave Busy after Cmd::Stop; stopping actor");
            hub.abort_actor(thread).await;
            let shutdown_deadline = Instant::now() + Duration::from_millis(500);
            while matches!(dispatch::thread_state(hub, thread, None), ThreadState::Busy)
                && Instant::now() < shutdown_deadline
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    if matches!(dispatch::thread_state(hub, thread, None), ThreadState::Busy) {
        tracing::error!(bot, thread, "aborting liveness reclaim: old thread still busy");
        return false;
    }

    // Step 2: Old turn has exited Busy; safely transition task state without double-spawning.
    super::rotate::release(hub, thread);
    {
        let mut state = hub.work.liveness.locked();
        state.reclaiming.remove(thread);
        state.probes.remove(thread);
    }

    let (reason_text, detail) = match reason {
        StaleReason::NeverStarted => (STALE_NEVER_STARTED, "never_started"),
        StaleReason::Quiet | StaleReason::HardStale => (STALE_LOST, "stopped_responding"),
    };
    let ended = tasks::change(hub, bot, |tasks| {
        Ok(end_claimed(tasks, thread, Outcome::Failed(Failure::Lost, reason_text.into())))
    });
    match ended {
        Ok(Some(over)) => {
            let failed = (over.0.status == Status::Failed).then(|| over.0.clone());
            if let Some(task) = failed {
                notify_group_failure(hub, bot, &task, reason_text, detail);
            }
            close(hub, bot, over, |_| {});
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(bot, thread, error = format!("{error:#}"), "liveness failed updating task box");
        }
    }

    hub.stop_actor(thread);
    dispatch::dispatch(hub, bot);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::calls::context::tests::{bot, hub};
    use serde_json::json;

    fn test_thresholds(ms: u64) -> Thresholds {
        let d = Duration::from_millis(ms);
        Thresholds {
            quiet: d,
            hard_stale: d,
            startup: Duration::from_millis(ms.max(1)),
            stop_grace: Duration::from_secs(3),
        }
    }

    #[test]
    fn an_active_tool_is_live_until_the_eighty_minute_hard_limit() {
        let now = Instant::now();
        let thresholds = Thresholds {
            quiet: Duration::from_mins(60),
            hard_stale: Duration::from_mins(80),
            startup: Duration::from_mins(10),
            stop_grace: Duration::from_secs(10),
        };
        let probe = |turn_started_mono, tool_since| Probe {
            turn_started_at: 0,
            turn_started_mono,
            last_entry_stamp: 0,
            last_activity: now.checked_sub(Duration::from_mins(75)).expect("earlier"),
            active_tool_id: Some("t1".into()),
            active_tool_stamp: 0,
            active_tool_since: tool_since,
        };
        let young = probe(
            now.checked_sub(Duration::from_mins(30)).expect("earlier"),
            Some(now.checked_sub(Duration::from_mins(75)).expect("earlier")),
        );
        assert_eq!(stale_reason(now, &young, None, &thresholds), None, "a running tool is not Quiet");
        let old = probe(
            now.checked_sub(Duration::from_mins(81)).expect("earlier"),
            Some(now.checked_sub(Duration::from_mins(79)).expect("earlier")),
        );
        assert_eq!(stale_reason(now, &old, None, &thresholds), Some(StaleReason::HardStale));
    }

    #[test]
    fn a_thread_waiting_on_the_user_is_reclaimed_at_eighty_minutes_too() {
        let now = Instant::now();
        let thresholds = Thresholds {
            quiet: Duration::from_mins(60),
            hard_stale: Duration::from_mins(80),
            startup: Duration::from_mins(10),
            stop_grace: Duration::from_secs(10),
        };
        let probe = Probe {
            turn_started_at: 0,
            turn_started_mono: now.checked_sub(Duration::from_mins(30)).expect("earlier"),
            last_entry_stamp: 0,
            last_activity: now,
            active_tool_id: None,
            active_tool_stamp: 0,
            active_tool_since: None,
        };
        assert_eq!(
            stale_reason(now, &probe, Some(now.checked_sub(Duration::from_mins(79)).expect("earlier")), &thresholds),
            None
        );
        assert_eq!(
            stale_reason(now, &probe, Some(now.checked_sub(Duration::from_mins(80)).expect("earlier")), &thresholds),
            Some(StaleReason::HardStale)
        );
    }

    #[test]
    fn startup_timeout_is_bounded_but_never_kills_a_slow_begun_or_progressed_task() {
        let thresholds = test_thresholds(1_000);
        assert!(!never_started_stale(false, Some(1_000), false, 1_999, &thresholds), "inside budget");
        assert!(never_started_stale(false, Some(1_000), false, 2_000, &thresholds), "past budget");
        assert!(!never_started_stale(true, Some(1_000), false, 99_999, &thresholds), "begin is progress");
        assert!(!never_started_stale(false, Some(1_000), true, 99_999, &thresholds), "entry is progress");
        assert!(!never_started_stale(false, None, false, 99_999, &thresholds), "unknown start waits");
        assert!(
            !never_started_stale(false, Some(2_000), false, 1_000, &thresholds),
            "clock rollback isn't elapsed time"
        );
    }

    #[test]
    fn agent_progressed_ignores_the_hosts_brief_and_counts_the_agents_own_work() {
        let entry = |kind: EntryKind, stamp: i64, data: serde_json::Value| Entry {
            seq: 1,
            id: "e1".into(),
            bot_id: "t1".into(),
            rev: 1,
            kind: kind.as_str().to_owned(),
            turn: 1,
            data,
            created_at: stamp,
            updated_at: stamp,
        };
        let host_brief = entry(EntryKind::User, 1_001, json!({"text": "brief", "from": "host"}));
        assert!(!agent_progressed(&[host_brief.clone()], 1_000), "the host's brief is not agent progress");
        let user_words = entry(EntryKind::User, 1_001, json!({"text": "my words"}));
        assert!(!agent_progressed(&[user_words], 1_000), "the user's opening words are not agent progress");
        for kind in [EntryKind::Agent, EntryKind::Thought, EntryKind::Tool, EntryKind::Plan] {
            let work = entry(kind, 1_001, json!({"text": "x"}));
            assert!(agent_progressed(&[work.clone()], 1_000), "{kind:?} after start is progress");
            assert!(!agent_progressed(&[work], 1_002), "{kind:?} before start is not progress this round");
        }
        assert!(!agent_progressed(&[], 1_000), "no entries, no progress");
    }

    #[test]
    fn never_started_failure_retries_releases_slot_fails_closed_and_notifies_once() {
        let final_hub = hub();
        let initial_hub = hub();
        let cfg = bot("b1", "Owner", "/tmp");
        initial_hub.store.save_bot(&cfg).expect("bot saved");
        let mut task = tasks::Task::waiting("Startup stuck", "brief", None, None, 0);
        task.thread = Some("thread-1".into());
        task.status = Status::Working;
        task.started_at = Some(1_000);
        task.execution_round = 1;
        task.chat = tasks::TaskChat::Group(tasks::FromGroup { id: "g1".into(), name: "Room".into() });
        tasks::change(&initial_hub, "b1", |tasks| {
            tasks.push(task.clone());
            Ok(())
        })
        .expect("task saved");

        let retried = tasks::change(&initial_hub, "b1", |tasks| {
            Ok(end_claimed(tasks, "thread-1", Outcome::Failed(Failure::Lost, STALE_NEVER_STARTED.into())))
        })
        .expect("change");
        assert!(retried.is_none(), "first failure is retried");
        let after = tasks::load(&initial_hub.store, "b1");
        assert_eq!(after[0].auto_retries, 1);
        assert_ne!(after[0].status, Status::Working);
        assert!(after.iter().all(|task| task.thread.as_deref() != Some("thread-1")), "slot released");
        assert!(
            tasks::change(&initial_hub, "b1", |tasks| {
                Ok(end_claimed(tasks, "thread-1", Outcome::Failed(Failure::Lost, STALE_NEVER_STARTED.into())))
            })
            .expect("change")
            .is_none(),
            "duplicate tick can't end the same thread twice"
        );

        final_hub.store.save_bot(&cfg).expect("bot saved");
        let mut final_task = after[0].clone();
        final_task.thread = Some("thread-2".into());
        final_task.status = Status::Working;
        final_task.started_at = Some(2_000);
        final_task.auto_retries = super::super::reliability::MAX_AUTO_RETRIES;
        final_task.execution_round = 2;
        tasks::change(&final_hub, "b1", |tasks| {
            tasks.push(final_task);
            Ok(())
        })
        .expect("task saved");
        let over = tasks::change(&final_hub, "b1", |tasks| {
            Ok(end_claimed(tasks, "thread-2", Outcome::Failed(Failure::Lost, STALE_NEVER_STARTED.into())))
        })
        .expect("change")
        .expect("retries exhausted fails closed");
        assert_eq!(over.0.status, Status::Failed);
        assert_eq!(over.0.failure, Some(Failure::Lost));
        assert_eq!(over.0.result.as_deref(), Some(STALE_NEVER_STARTED));

        notify_group_failure(&final_hub, "b1", &over.0, STALE_NEVER_STARTED, "never_started");
        notify_group_failure(&final_hub, "b1", &over.0, STALE_NEVER_STARTED, "never_started");
        let lane = crate::store::Lane::main("g1");
        let entries = final_hub.store.history(&lane.chat, i64::MAX, 100).expect("history");
        let notices: Vec<_> = entries.iter().filter(|entry| entry.data.get("livenessFailure").is_some()).collect();
        assert_eq!(notices.len(), 1, "repeated ticks restart can't wake twice");
        assert_eq!(notices[0].data["livenessFailure"]["reason"], "never_started");
        assert_eq!(notices[0].data["livenessFailure"]["autoRetries"], super::super::reliability::MAX_AUTO_RETRIES);
        assert_eq!(notices[0].data["mentions"], json!([]), "group has no configured admin here");
    }

    #[test]
    fn terminal_group_failure_hands_on_to_admin_once_with_bot_reason_and_cooldown() {
        let hub = hub();
        let cfg = bot("reviewer", "Reviewer", "/tmp");
        hub.store.save_bot(&cfg).expect("bot saved");
        let thread_cfg =
            crate::store::BotConfig { id: "thread-1".into(), thread_of: Some("reviewer".into()), ..cfg.clone() };
        hub.store.save_bot(&thread_cfg).expect("thread saved");
        let login = crate::agent::fallback::login(&thread_cfg, 0);
        let cooldown_started = now_ms() - 1_000;
        crate::agent::fallback::rest::record(
            &hub.store,
            &login,
            crate::agent::fallback::Reason::NotStarting,
            cooldown_started,
            None,
        );
        hub.store.kv_set("group_meta:g1", &json!({"adminId": "lead-1"}).to_string()).expect("group meta saved");
        let mut task = tasks::Task::waiting("Review stage", "brief", None, None, 0);
        task.thread = Some("thread-1".into());
        task.status = Status::Failed;
        task.execution_round = 2;
        task.failure = Some(Failure::Start);
        task.result = Some("couldn't start".into());
        task.chat = tasks::TaskChat::Group(tasks::FromGroup { id: "g1".into(), name: "Room".into() });

        notify_terminal_group_failure(&hub, "reviewer", &task);
        notify_terminal_group_failure(&hub, "reviewer", &task);
        let entries = hub.store.history("g1", i64::MAX, 100).expect("history");
        let notices: Vec<_> = entries.iter().filter(|e| e.data.get("groupFailure").is_some()).collect();
        assert_eq!(notices.len(), 1, "a repeat tick must not wake the admin twice");
        let info = &notices[0].data["groupFailure"];
        assert_eq!(info["nextOwner"], "lead-1");
        assert_eq!(info["bot"], "reviewer");
        assert_eq!(info["reason"], "its agent could not start");
        assert_eq!(info["detail"], "couldn't start");
        assert_eq!(info["cooldown"]["reason"], "couldn't start");
        assert_eq!(notices[0].data["mentions"], json!(["lead-1"]), "the next owner is woken");

        // A liveness reclaim already told this admin: don't add a second handoff for the same round.
        let liveness_key = format!("liveness-failure:reviewer:{}:2", task.id);
        hub.add_entry_once(
            &liveness_key,
            &crate::store::Lane::main("g1"),
            EntryKind::Notice,
            0,
            &json!({"text": "already told"}),
        )
        .expect("liveness notice");
        notify_terminal_group_failure(&hub, "reviewer", &task);
        assert_eq!(
            hub.store
                .history("g1", i64::MAX, 100)
                .expect("history")
                .iter()
                .filter(|e| e.data.get("groupFailure").is_some())
                .count(),
            1
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reclaim_stops_old_turn_before_requeue_no_double_spawn() {
        crate::agent::init_runtime();
        let hub = hub();
        let dir = std::env::temp_dir().join(format!("codync-live-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let agent_script = dir.join("hang_until_cancel.py");
        let marker_dir = dir.join("prompts");
        std::fs::create_dir_all(&marker_dir).expect("mkdir prompts");
        std::fs::write(
            &agent_script,
            format!(
                r#"import json, os, sys

marker_dir = {marker_dir:?}
prompt_id_box = [None]
count = [0]

def handle(msg):
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        out = {{"jsonrpc": "2.0", "id": mid, "result": {{"protocolVersion": 1, "agentInfo": {{"name": "Custom", "version": "1.0"}}}}}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif m == "session/new":
        out = {{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": "s1"}}}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif m == "session/prompt":
        prompt_id_box[0] = mid
        count[0] += 1
        open(os.path.join(marker_dir, f"prompt-{{os.getpid()}}-{{count[0]}}"), "w").close()
    elif m == "session/cancel":
        pid = prompt_id_box[0]
        if pid is not None:
            prompt_id_box[0] = None
            out = {{"jsonrpc": "2.0", "id": pid, "result": {{"stopReason": "cancelled"}}}}
            sys.stdout.write(json.dumps(out) + "\n")
            sys.stdout.flush()
    elif mid is not None:
        out = {{"jsonrpc": "2.0", "id": mid, "result": {{}}}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()

for line in sys.stdin:
    if line.strip():
        handle(json.loads(line))
"#,
                marker_dir = marker_dir.to_str().unwrap()
            ),
        )
        .expect("write agent script");

        let mut parent = bot("b1", "Mika", dir.to_str().unwrap());
        parent.command = Some(format!("python3 -u {}", agent_script.display()));
        parent.backend = "custom".into();
        hub.store.save_bot(&parent).expect("parent saved");

        // Dispatch a real task to spawn thread-1 and begin its turn.
        let task = json!({
            "id": "i1",
            "title": "Hang once",
            "brief": "wait until cancelled",
            "status": "waiting",
            "order": 1,
            "createdAt": 1
        });
        hub.store.kv_set(&format!("{}b1", tasks::PREFIX), &json!([task]).to_string()).expect("task saved");
        dispatch::dispatch(&hub, "b1");

        let first_task = tasks::load(&hub.store, "b1").remove(0);
        let thread1 = first_task.thread.clone().expect("thread1 dispatched");
        // Wait until thread1 reaches BotStatus::Working AND session/prompt reached the agent.
        let wait_start = Instant::now();
        while hub.runtime(&thread1).status != BotStatus::Working
            || std::fs::read_dir(&marker_dir).expect("read").count() < 1
        {
            assert!(wait_start.elapsed() < Duration::from_secs(8), "thread1 never entered session/prompt");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // 1. liveness.hard = "off" -> never reclaims.
        hub.store.kv_set("liveness.hard", "off").expect("kv off");
        let stale_wall = now_ms() + 10_000;
        scan_with(&hub, Instant::now() + Duration::from_secs(10), stale_wall, false, test_thresholds(50)).await;
        assert_eq!(tasks::load(&hub.store, "b1")[0].status, Status::Working);
        assert_eq!(tasks::load(&hub.store, "b1")[0].thread.as_deref(), Some(thread1.as_str()));

        // 2. slept == true -> never reclaims on wakeup.
        hub.store.kv_delete("liveness.hard").expect("kv delete");
        scan_with(&hub, Instant::now() + Duration::from_secs(10), stale_wall, true, test_thresholds(50)).await;
        assert_eq!(tasks::load(&hub.store, "b1")[0].status, Status::Working);
        assert_eq!(tasks::load(&hub.store, "b1")[0].thread.as_deref(), Some(thread1.as_str()));

        // 3. Real reclaim: sends Cmd::Stop, waits until thread1 leaves Working, then requeues once & spawns thread2.
        scan_with(&hub, Instant::now() + Duration::from_secs(10), stale_wall, false, test_thresholds(50)).await;
        assert_ne!(hub.runtime(&thread1).status, BotStatus::Working, "old thread must leave Working before requeue");
        assert!(!hub.has_actor(&thread1), "old thread actor must be stopped");
        let after_first = tasks::load(&hub.store, "b1");
        assert_eq!(after_first.len(), 1);
        assert!(after_first[0].restarted, "task must record restarted = true");
        let thread2 = after_first[0].thread.clone().expect("task redispatched onto thread2");
        assert_ne!(thread2, thread1, "must dispatch a fresh thread rather than double-spawning");

        // Wait for thread2 to enter session/prompt.
        let wait_t2 = Instant::now();
        while hub.runtime(&thread2).status != BotStatus::Working
            || std::fs::read_dir(&marker_dir).expect("read").count() < 2
        {
            assert!(wait_t2.elapsed() < Duration::from_secs(8), "thread2 never entered session/prompt");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Each remaining retry stops the previous actor before creating a fresh execution.
        let mut previous_thread = thread2;
        for retry in 1..=super::super::reliability::MAX_AUTO_RETRIES {
            scan_with(&hub, Instant::now() + Duration::from_secs(20), now_ms() + 20_000, false, test_thresholds(50))
                .await;
            let after = tasks::load(&hub.store, "b1");
            assert!(!hub.has_actor(&previous_thread));
            assert_ne!(hub.runtime(&previous_thread).status, BotStatus::Working);
            if retry == super::super::reliability::MAX_AUTO_RETRIES {
                assert_eq!(after[0].status, Status::Failed);
                assert_eq!(after[0].failure, Some(Failure::Lost));
                assert_eq!(after[0].result.as_deref(), Some(STALE_LOST));
                break;
            }
            assert_eq!(after[0].auto_retries, retry + 1);
            let next_thread = after[0].thread.clone().expect("retried onto fresh thread");
            assert_ne!(next_thread, previous_thread);
            previous_thread = next_thread;
            let started = Instant::now();
            while hub.runtime(&previous_thread).status != BotStatus::Working
                || std::fs::read_dir(&marker_dir).expect("read").count() < usize::from(retry) + 2
            {
                assert!(started.elapsed() < Duration::from_secs(8), "retried thread never entered session/prompt");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_with_never_started_reclaims_began_false_slot_and_keeps_group_task_count_consistent() {
        fn notices(hub: &Hub) -> Vec<crate::store::Entry> {
            let entries = hub.store.history("g1", i64::MAX, 100).expect("history");
            entries.iter().filter(|entry| entry.data.get("livenessFailure").is_some()).cloned().collect()
        }
        crate::agent::init_runtime();
        let hub = hub();
        let dir = std::env::temp_dir().join(format!("codync-never-started-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let init_dir = dir.join("initialize");
        std::fs::create_dir_all(&init_dir).expect("mkdir initialize");
        let agent_script = dir.join("stall_prompt.py");
        std::fs::write(
            &agent_script,
            format!(
                r#"import json, os, sys

init_dir = {init_dir:?}

for line in sys.stdin:
    if not line.strip():
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        open(os.path.join(init_dir, f"initialize-{{os.getpid()}}"), "w").close()
    elif m == "session/new":
        out = {{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": "s1"}}}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif m == "session/cancel":
        out = {{"jsonrpc": "2.0", "id": mid, "result": {{}}}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
"#,
                init_dir = init_dir.to_str().unwrap()
            ),
        )
        .expect("write agent script");

        let mut parent = bot("b1", "Mika", dir.to_str().unwrap());
        parent.command = Some(format!("python3 -u {}", agent_script.display()));
        parent.backend = "custom".into();
        hub.store.save_bot(&parent).expect("parent saved");
        let mut group = bot("g1", "Room", dir.to_str().unwrap());
        group.kind = crate::store::BotKind::Group;
        group.members = vec!["b1".into()];
        hub.store.save_bot(&group).expect("group saved");
        hub.store.kv_set("group_meta:g1", &json!({"adminId": "admin"}).to_string()).expect("group meta saved");

        let count_live =
            || crate::plugins::bundled::group_unfinished_summary(&hub, "g1").expect("group summary").active_work;
        let wait_initialize = async |expected: usize| {
            let started = Instant::now();
            while std::fs::read_dir(&init_dir).expect("read initialize").count() < expected {
                assert!(started.elapsed() < Duration::from_secs(8), "agent never reached initialize ({expected})");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let task = json!({
            "id": "i1",
            "title": "Never started",
            "brief": "wait until cancelled",
            "status": "waiting",
            "order": 1,
            "createdAt": 1,
            "chat": {"group": {"id": "g1", "name": "Room"}}
        });
        hub.store.kv_set(&format!("{}b1", tasks::PREFIX), &json!([task]).to_string()).expect("task saved");
        dispatch::dispatch(&hub, "b1");

        let first_task = tasks::load(&hub.store, "b1").remove(0);
        let thread1 = first_task.thread.clone().expect("thread1 dispatched");
        wait_initialize(1).await;
        let wait_working = Instant::now();
        while hub.runtime(&thread1).status != BotStatus::Working {
            assert!(wait_working.elapsed() < Duration::from_secs(8), "thread1 never turned Working");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // A short natural threshold: the scan waits for real elapsed time past the task's dispatch stamp.
        let wait_past_start = async |started_at: i64| {
            while now_ms() - started_at < 200 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };

        assert_eq!(count_live(), 1, "the began=false occupying task is one real unfinished task");
        let first_task = tasks::load(&hub.store, "b1")[0].clone();
        assert!(!first_task.began, "fixture never began");
        let first_started = first_task.started_at.expect("dispatch stamped started_at");
        let first_history = hub.store.history(&thread1, i64::MAX, 100).expect("thread1 history");
        assert!(
            first_history.iter().any(|e| e.data["from"] == "host" && e.updated_at >= first_started),
            "the host's task brief lands in the thread after started_at and must not read as progress"
        );

        wait_past_start(first_started).await;
        scan_with(&hub, Instant::now(), now_ms(), false, test_thresholds(50)).await;
        assert_eq!(notices(&hub).len(), 0, "the first reclaim is a retry, not an admin notice");
        assert_ne!(hub.runtime(&thread1).status, BotStatus::Working, "old thread left Working before requeue");
        assert!(!hub.has_actor(&thread1), "old thread actor stopped and slot released");
        let after_first = tasks::load(&hub.store, "b1");
        assert_eq!(after_first.len(), 1, "reclaim never duplicates the task");
        assert_eq!(after_first[0].auto_retries, 1);
        assert!(!after_first[0].began, "requeued task is back to began=false");
        assert_eq!(count_live(), 1, "reclaim/retry keeps the real task count unchanged");
        let thread2 = after_first[0].thread.clone().expect("task redispatched onto thread2");
        assert_ne!(thread2, thread1, "retry occupies a fresh thread slot");

        wait_initialize(2).await;
        let wait_working2 = Instant::now();
        while hub.runtime(&thread2).status != BotStatus::Working {
            assert!(wait_working2.elapsed() < Duration::from_secs(8), "thread2 never turned Working");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let mut previous_thread = thread2;
        for retry in 1..=super::super::reliability::MAX_AUTO_RETRIES {
            wait_initialize(usize::from(retry) + 1).await;
            let wait_retry_working = Instant::now();
            while hub.runtime(&previous_thread).status != BotStatus::Working {
                assert!(wait_retry_working.elapsed() < Duration::from_secs(8), "retried thread never turned Working");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let current = tasks::load(&hub.store, "b1")[0].clone();
            let started = current.started_at.expect("retried thread started at");
            assert!(!current.began, "retried thread still never began");
            let history = hub.store.history(&previous_thread, i64::MAX, 100).expect("retried history");
            assert!(
                history.iter().any(|e| e.data["from"] == "host" && e.updated_at >= started),
                "the retry's brief is posted after its started_at too"
            );
            wait_past_start(started).await;
            scan_with(&hub, Instant::now(), now_ms(), false, test_thresholds(50)).await;
            let after = tasks::load(&hub.store, "b1");
            assert_eq!(after.len(), 1, "no extra task is created across retries");
            assert!(!hub.has_actor(&previous_thread), "each retry releases the previous slot");
            assert!(!after[0].began, "began stays false across retries");
            if retry == super::super::reliability::MAX_AUTO_RETRIES {
                assert_eq!(after[0].status, Status::Failed);
                assert_eq!(after[0].failure, Some(Failure::Lost));
                assert_eq!(after[0].result.as_deref(), Some(STALE_NEVER_STARTED));
                assert_eq!(count_live(), 0, "terminal failure removes the real task exactly once");
                break;
            }
            assert_eq!(count_live(), 1, "active count stays exact while retrying");
            assert_eq!(after[0].auto_retries, retry + 1);
            let next_thread = after[0].thread.clone().expect("retried onto fresh thread");
            assert_ne!(next_thread, previous_thread);
            previous_thread = next_thread;
        }

        let final_notices = notices(&hub);
        assert_eq!(final_notices.len(), 1, "the admin is woken once when retries are exhausted");
        assert_eq!(final_notices[0].data["livenessFailure"]["reason"], "never_started");
        assert_eq!(final_notices[0].data["livenessFailure"]["message"], STALE_NEVER_STARTED);
        assert_eq!(final_notices[0].data["livenessFailure"]["began"], false);
        assert_eq!(
            final_notices[0].data["livenessFailure"]["autoRetries"],
            super::super::reliability::MAX_AUTO_RETRIES
        );
        assert_eq!(final_notices[0].data["mentions"], json!(["admin"]), "group admin takes over");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn slow_start_with_real_agent_progress_is_not_reclaimed_as_never_started() {
        crate::agent::init_runtime();
        let hub = hub();
        let dir = std::env::temp_dir().join(format!("codync-slow-start-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mark_dir = dir.join("prompts");
        std::fs::create_dir_all(&mark_dir).expect("mkdir promts");
        let agent_script = dir.join("slow_start_agent.py");
        std::fs::write(
            &agent_script,
            format!(
                r#"import json, os, sys

marker_dir = {mark_dir:?}

for line in sys.stdin:
    if not line.strip():
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        out = {{"jsonrpc": "2.0", "id": mid, "result": {{"protocolVersion": 1, "agentInfo": {{"name": "Custom", "version": "1.0"}}}}}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif m == "session/new":
        out = {{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": "s1"}}}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif m == "session/prompt":
        open(os.path.join(marker_dir, f"prompt-{{os.getpid()}}"), "w").close()
    elif mid is not None:
        out = {{"jsonrpc": "2.0", "id": mid, "result": {{}}}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
"#,
                mark_dir = mark_dir.to_str().unwrap()
            ),
        )
        .expect("write agent script");

        let mut parent = bot("b1", "Mika", dir.to_str().unwrap());
        parent.command = Some(format!("python3 -u {}", agent_script.display()));
        parent.backend = "custom".into();
        hub.store.save_bot(&parent).expect("parent saved");
        let task = json!({
            "id": "s1",
            "title": "Slow start",
            "brief": "waits after beginning",
            "status": "waiting",
            "order": 1,
            "createdAt": 1
        });
        hub.store.kv_set(&format!("{}b1", tasks::PREFIX), &json!([task]).to_string()).expect("task saved");
        dispatch::dispatch(&hub, "b1");

        let thread = tasks::load(&hub.store, "b1").remove(0).thread.expect("thread dispatched");
        let waiting = Instant::now();
        while hub.runtime(&thread).status != BotStatus::Working
            || std::fs::read_dir(&mark_dir).expect("read promts").count() < 1
            || !tasks::load(&hub.store, "b1")[0].began
        {
            assert!(waiting.elapsed() < Duration::from_secs(8), "thread never began its session");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let task_started = tasks::load(&hub.store, "b1")[0].started_at.expect("started at");
        while now_ms() - task_started < 200 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let thresholds = Thresholds {
            quiet: Duration::from_secs(3600),
            hard_stale: Duration::from_secs(3600),
            startup: Duration::from_millis(50),
            stop_grace: Duration::from_secs(3),
        };
        scan_with(&hub, Instant::now(), now_ms(), false, thresholds).await;
        let after = tasks::load(&hub.store, "b1");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].status, Status::Working, "a begun task past startup isn't reclaimed as NeverStarted");
        assert_eq!(after[0].auto_retries, 0);
        assert_eq!(after[0].thread.as_deref(), Some(thread.as_str()), "its thread is kept");
        assert!(hub.has_actor(&thread), "its agent actor is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
