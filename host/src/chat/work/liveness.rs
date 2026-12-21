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
use crate::store::{EntryKind, Store, now_ms};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_mins(1);
const QUIET_MAX: Duration = Duration::from_hours(1);
const HARD_STALE_MAX: Duration = Duration::from_mins(80);
const STOP_GRACE: Duration = Duration::from_secs(10);
const RECENT_ENTRIES: i64 = 50;

pub(super) const STALE_LOST: &str = "its agent stopped responding";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StaleReason {
    Quiet,
    HardStale,
}

#[derive(Clone, Copy, Debug)]
struct Thresholds {
    quiet: Duration,
    hard_stale: Duration,
    stop_grace: Duration,
}

impl Thresholds {
    fn from_env() -> Self {
        Self {
            quiet: env_secs("CODYNC_LIVENESS_QUIET_SECS", QUIET_MAX),
            hard_stale: env_secs("CODYNC_LIVENESS_HARD_SECS", HARD_STALE_MAX),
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

async fn scan_with(hub: &Arc<Hub>, now_mono: Instant, now_wall: i64, slept: bool, thresholds: Thresholds) {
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
            if !matches!(rt.status, BotStatus::Working | BotStatus::NeedsYou) {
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
            hub.stop_actor(thread);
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

    let ended = tasks::change(hub, bot, |tasks| {
        Ok(end_claimed(tasks, thread, Outcome::Failed(Failure::Lost, STALE_LOST.into())))
    });
    match ended {
        Ok(Some(over)) => {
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
        Thresholds { quiet: d, hard_stale: d, stop_grace: Duration::from_secs(3) }
    }

    #[test]
    fn an_active_tool_is_live_until_the_eighty_minute_hard_limit() {
        let now = Instant::now();
        let thresholds = Thresholds {
            quiet: Duration::from_mins(60),
            hard_stale: Duration::from_mins(80),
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
}
