//! Re-delivers a thread's queued messages when its turn ended and its actor went idle.
//!
//! The actor queue lives in memory, so a message queued just as its turn ends (most commonly the host's
//! request for the task's report) can stay `queued` in SQLite while nothing runs it: the task then stays
//! `working` with no report reaching its chat. This pass is idempotent, persists a claim per entry, never
//! touches a running turn (or a task waiting on background work, a user card or another bot), and never
//! closes a task itself; the normal report/settlement path does that once the message runs.

use super::phase::Phase;
use super::{Settling, Status, ask_for_report, tasks};
use crate::hub::{BotStatus, Hub};
use std::sync::Arc;
use std::time::Duration;

const GRACE: Duration = Duration::from_secs(120);

fn grace() -> Duration {
    std::env::var("CODYNC_LIVENESS_RECONCILE_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .map_or(GRACE, Duration::from_secs)
}

fn claim(hub: &Hub, key: &str, now: i64, grace: Duration) -> bool {
    let Some(previous) = hub.store.kv_get(key).and_then(|value| value.parse::<i64>().ok()) else {
        return hub.store.kv_set(key, &now.to_string()).is_ok();
    };
    if now.saturating_sub(previous) < i64::try_from(grace.as_millis()).unwrap_or(i64::MAX) {
        return false;
    }
    hub.store.kv_set(key, &now.to_string()).is_ok()
}

fn release(hub: &Hub, key: &str) {
    let _ = hub.store.kv_delete(key);
}

pub(super) fn run(hub: &Arc<Hub>) {
    reconcile_with(hub, crate::store::now_ms(), grace());
}

pub(super) fn reconcile_with(hub: &Arc<Hub>, now: i64, grace: Duration) {
    for bot in tasks::bots(&hub.store) {
        if hub.store.bot(&bot).ok().flatten().is_none_or(|row| row.deleted) {
            continue;
        }
        let ids: Vec<(String, String)> = tasks::load(&hub.store, &bot)
            .into_iter()
            .filter(|task| task.status == Status::Working)
            .filter_map(|task| task.thread.map(|thread| (task.id, thread)))
            .collect();
        for (task_id, thread) in ids {
            if super::liveness::is_reclaiming(hub, &thread) {
                continue;
            }
            let rt = hub.runtime(&thread);
            if matches!(rt.status, BotStatus::Working | BotStatus::NeedsYou) || !rt.background.is_empty() {
                continue;
            }
            let Some(task) = tasks::load(&hub.store, &bot).into_iter().find(|task| task.id == task_id) else {
                continue;
            };
            let phase = super::phase::of(hub, &task);
            if matches!(phase, Some(Phase::Awaiting(_) | Phase::Background | Phase::Turn)) {
                continue;
            }
            let all_queued = hub.store.queued_entries(&thread).unwrap_or_else(|error| {
                tracing::warn!(thread, error = format!("{error:#}"), "couldn't read queued messages for reconcile");
                Vec::new()
            });
            let cutoff = now - i64::try_from(grace.as_millis()).unwrap_or(i64::MAX);
            let queued: Vec<_> = all_queued.iter().filter(|entry| entry.updated_at <= cutoff).cloned().collect();
            for entry in &queued {
                let key = format!("work.reconcile.queued.{}", entry.id);
                if !claim(hub, &key, now, grace) {
                    continue;
                }
                if !hub.has_actor(&thread)
                    && let Ok(Some(row)) = hub.store.bot(&thread)
                    && !row.deleted
                {
                    hub.spawn_bot(row.config);
                }
                let outcome = crate::chat::messages::hand_on_again(hub, entry);
                if !matches!(outcome, crate::analytics::QueuedRestore::Sent) {
                    release(hub, &key);
                }
            }
            if !queued.is_empty() {
                continue;
            }
            // A task already in `Settling` owns its original report deadline. The normal settle path has already
            // posted the request; refreshing `Settling::at` here would let a repeated watchdog tick extend the
            // deadline forever. Only recover the missing phase after a turn/session ended without asking at all.
            let (why, key) = match phase {
                None if task.began && task.settling.is_none() && all_queued.is_empty() => (
                    super::phase::SettleWhy::NoText,
                    format!("work.reconcile.idle.{}.{}.{}", bot, task.id, task.execution_round),
                ),
                _ => continue,
            };
            if !claim(hub, &key, now, grace) {
                continue;
            }
            let updated = tasks::change(hub, &bot, |tasks| {
                let Some(task) = tasks::of_thread_mut(tasks, &thread) else {
                    return Ok(false);
                };
                task.settling = Some(Settling::now(why));
                Ok(true)
            });
            let Ok(true) = updated else {
                release(hub, &key);
                continue;
            };
            let Ok(Some(row)) = hub.store.bot(&thread) else {
                continue;
            };
            if !hub.has_actor(&thread) {
                hub.spawn_bot(row.config.clone());
            }
            if !ask_for_report(hub, &row.config, why) {
                tracing::warn!(thread, "couldn't re-ask a thread for its report during reconcile");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::bot::Cmd;
    use crate::chat::calls::context::tests::{bot, hub};
    use crate::chat::work::tasks::Task;
    use crate::store::{BotConfig, EntryKind, Lane};
    use serde_json::json;

    fn fixture() -> (Arc<Hub>, BotConfig) {
        let hub = hub();
        let owner = bot("b1", "Owner", "/tmp");
        hub.store.save_bot(&owner).expect("owner saved");
        let thread = BotConfig { id: "thread-1".into(), thread_of: Some("b1".into()), ..owner.clone() };
        hub.store.save_bot(&thread).expect("thread saved");
        let mut task = Task::waiting("Stuck report", "brief", None, None, 0);
        task.thread = Some("thread-1".into());
        task.status = Status::Working;
        task.started_at = Some(1);
        task.began = true;
        task.execution_round = 1;
        tasks::change(&hub, "b1", |tasks| {
            tasks.push(task);
            Ok(())
        })
        .expect("task saved");
        (hub, thread)
    }

    fn queued(hub: &Hub, text: &str) -> crate::store::Entry {
        hub.store
            .insert_entry(
                &Lane::main("thread-1"),
                EntryKind::User,
                1,
                &json!({"text": text, "from": "host", "status": "queued"}),
            )
            .expect("queued entry")
    }

    #[tokio::test]
    async fn queued_report_request_after_turn_end_is_redelivered_once_and_task_stays_open() {
        let (hub, _thread) = fixture();
        let entry = queued(&hub, "Please report");
        let mut rx = hub.attach_bot_for_test("thread-1");
        let now = entry.updated_at + 10_000_000;
        reconcile_with(&hub, now, Duration::from_secs(120));
        let cmd = rx.try_recv().expect("queued report request delivered");
        match cmd {
            Cmd::Send { entry_id, .. } => assert_eq!(entry_id, entry.id),
            _ => panic!("expected Cmd::Send"),
        }
        reconcile_with(&hub, now + 1_000, Duration::from_secs(120));
        assert!(rx.try_recv().is_err(), "repeat/most-restart pass must not deliver twice");
        reconcile_with(&hub, now + 120_000, Duration::from_secs(120));
        assert!(rx.try_recv().is_ok(), "a still queued message is recoverable after a lost enqueue");
        assert!(hub.store.kv_get(&format!("work.reconcile.queued.{}", entry.id)).is_some());
        let task = tasks::load(&hub.store, "b1").remove(0);
        assert_eq!(task.status, Status::Working, "reconcile doesn't close a live task");
    }

    #[tokio::test]
    async fn idle_thread_after_turn_end_is_asked_for_report_without_closing_task() {
        let (hub, _thread) = fixture();
        let mut rx = hub.attach_bot_for_test("thread-1");
        let now = crate::store::now_ms();
        reconcile_with(&hub, now, Duration::from_secs(120));
        assert!(rx.try_recv().is_ok(), "an ended turn with a working task must be asked for its report");
        let task = tasks::load(&hub.store, "b1").remove(0);
        assert_eq!(task.status, Status::Working, "reconcile never closes the task itself");
        assert!(task.settling.is_some());
        reconcile_with(&hub, now + 1_000, Duration::from_secs(120));
        assert!(rx.try_recv().is_err(), "a repeat tick must not wake the thread twice");
    }

    #[tokio::test]
    async fn an_existing_settling_deadline_is_not_refreshed_by_reconcile() {
        let (hub, _thread) = fixture();
        let original = Settling { at: 10_000, why: crate::chat::work::SettleWhy::NoText };
        tasks::change(&hub, "b1", |tasks| {
            tasks::of_thread_mut(tasks, "thread-1").expect("fixture task").settling = Some(original);
            Ok(())
        })
        .expect("save settling task");

        reconcile_with(&hub, original.at + 121_000, Duration::from_secs(120));

        let task = tasks::load(&hub.store, "b1").remove(0);
        assert_eq!(task.settling, Some(original), "reconcile must preserve the original report deadline");
    }

    #[tokio::test]
    async fn running_turn_and_young_queue_are_left_alone() {
        let (hub, _thread) = fixture();
        let entry = queued(&hub, "later");
        let mut rx = hub.attach_bot_for_test("thread-1");
        hub.set_runtime("thread-1", |rt| rt.status = BotStatus::Working);
        reconcile_with(&hub, entry.updated_at + 10_000_000, Duration::from_secs(120));
        assert!(rx.try_recv().is_err(), "a running turn keeps its queue");
        hub.set_runtime("thread-1", |rt| rt.status = BotStatus::Idle);
        reconcile_with(&hub, entry.updated_at + 1_000, Duration::from_secs(120));
        assert!(rx.try_recv().is_err(), "inside grace nothing is redelivered");
        assert_eq!(tasks::load(&hub.store, "b1")[0].status, Status::Working);
    }
}
