//! Letters for computers that are away: kept, and sent once they answer again. The same retry
//! pass opens a connection to each member this computer has none open to.

use super::{Inner, locked};
use crate::wire::{Envelope, Request, Response};
use anyhow::{Result, bail};
use iroh::EndpointId;
use std::collections::HashSet;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime};
use tokio::task::JoinHandle;

/// A letter for a computer that is away waits this long, then goes.
const KEEP_FOR: Duration = Duration::from_hours(24);
const MAX_WAITING: usize = 200;
const RETRY_EVERY: Duration = Duration::from_secs(30);
/// How often it checks whether the computer slept.
const LOOK_EVERY: Duration = Duration::from_secs(5);
const RESYNC_EVERY: Duration = Duration::from_hours(6);
const BACKOFF_STEPS: [Duration; 5] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_mins(1),
];
const JITTER_FRACTION: f64 = 0.20;

#[derive(Clone, Copy, Debug)]
pub(super) struct BackoffState {
    failures: u32,
    next_retry_at: Instant,
}

pub(super) fn compute_backoff_delay(failures: u32, jitter_unit: f64) -> Duration {
    let idx = usize::try_from(failures).unwrap_or(usize::MAX).min(BACKOFF_STEPS.len() - 1);
    let base_ms = BACKOFF_STEPS[idx].as_secs_f64() * 1000.0;
    let clamped = jitter_unit.clamp(-1.0, 1.0);
    let jittered_ms = (base_ms * (1.0 + JITTER_FRACTION * clamped)).round().max(1.0);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "bounded positive milliseconds")]
    let ms = jittered_ms as u64;
    Duration::from_millis(ms)
}

fn random_jitter_unit() -> f64 {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    let raw = u64::from_le_bytes(bytes);
    (raw as f64 / (u64::MAX as f64 / 2.0)) - 1.0
}

pub(super) struct Queued {
    to: EndpointId,
    envelope: Envelope,
    since: Instant,
}

impl Inner {
    pub(super) fn notify_retry(&self) {
        self.retry_notify.notify_one();
    }

    pub(super) fn backoff_reset(&self, id: EndpointId) {
        locked(&self.peer_backoff).remove(&id);
    }

    pub(super) fn backoff_clear(&self) {
        locked(&self.peer_backoff).clear();
    }

    pub(super) fn backoff_record_failure(&self, id: EndpointId) -> Duration {
        self.backoff_record_failure_with(id, Instant::now(), random_jitter_unit())
    }

    fn backoff_record_failure_with(&self, id: EndpointId, now: Instant, jitter_unit: f64) -> Duration {
        let mut map = locked(&self.peer_backoff);
        let failures = map.get(&id).map_or(0, |s| s.failures);
        let delay = compute_backoff_delay(failures, jitter_unit);
        map.insert(id, BackoffState { failures: failures.saturating_add(1), next_retry_at: now + delay });
        delay
    }

    pub(super) fn backoff_due(&self, id: EndpointId, now: Instant) -> bool {
        locked(&self.peer_backoff).get(&id).is_none_or(|s| s.next_retry_at <= now)
    }

    fn due_peers(&self) -> HashSet<EndpointId> {
        let mut due: HashSet<EndpointId> = {
            let mut outbox = locked(&self.outbox);
            outbox.retain(|q| q.since.elapsed() < KEEP_FOR);
            outbox.iter().map(|q| q.to).collect()
        };
        due.extend(self.unconnected());
        due
    }

    pub(super) fn next_retry_wait(&self) -> Duration {
        let now = Instant::now();
        let due = self.due_peers();
        if due.is_empty() {
            return RETRY_EVERY;
        }
        let map = locked(&self.peer_backoff);
        let mut earliest: Option<Instant> = None;
        for id in &due {
            match map.get(id) {
                None => return Duration::ZERO,
                Some(state) if state.next_retry_at <= now => return Duration::ZERO,
                Some(state) => {
                    earliest = Some(earliest.map_or(state.next_retry_at, |e| e.min(state.next_retry_at)));
                }
            }
        }
        earliest.map_or(RETRY_EVERY, |at| at.saturating_duration_since(now).min(RETRY_EVERY))
    }

    pub(super) fn queue(&self, to: EndpointId, envelope: Envelope) -> Result<()> {
        let mut outbox = locked(&self.outbox);
        if outbox.len() >= MAX_WAITING {
            bail!("too many letters are waiting for computers that are away");
        }
        outbox.push(Queued { to, envelope, since: Instant::now() });
        drop(outbox);
        self.notify_retry();
        Ok(())
    }

    /// Sends what waited for `id`, in order, now that it answered.
    pub(super) fn flush(self: Arc<Self>, id: EndpointId) {
        let waiting: Vec<Queued> = {
            let mut outbox = locked(&self.outbox);
            let (theirs, rest) = std::mem::take(&mut *outbox).into_iter().partition(|q| q.to == id);
            *outbox = rest;
            theirs
        };
        if waiting.is_empty() {
            return;
        }
        tokio::spawn(async move {
            let mut left = waiting.into_iter();
            while let Some(q) = left.next() {
                match self.call(id, &Request::Deliver { envelope: q.envelope.clone() }).await {
                    Ok(Response::Refused { reason }) => {
                        // ponytail: dropped with a log line; a delivery-report channel when the host needs it.
                        tracing::warn!(id = %q.envelope.id, reason, "a waiting letter was refused");
                    }
                    // Still starting there, or away again: it waits for the next answer.
                    Ok(Response::Later { .. }) | Err(_) => {
                        let mut outbox = locked(&self.outbox);
                        outbox.push(q);
                        outbox.extend(left);
                        drop(outbox);
                        self.notify_retry();
                        return;
                    }
                    Ok(_) => {}
                }
            }
        });
    }

    /// Says hello to every computer letters wait for and every one with no open connection whose
    /// backoff has elapsed: one that gets through opens a connection and flushes that computer's
    /// letters.
    pub(super) async fn retry(self: &Arc<Self>) {
        let now = Instant::now();
        let due: Vec<EndpointId> = self.due_peers().into_iter().filter(|id| self.backoff_due(*id, now)).collect();
        if !due.is_empty() {
            self.hello_each(due).await;
        }
    }
}

/// Letters for computers that were away go out when those answer; this asks them on an
/// event-driven schedule with per-peer exponential backoff and ±20% jitter, and every computer
/// this one has no open connection to, so a computer whose firewall lets in only what it started
/// opens one the others then write over. And every few hours it compares rosters with everyone,
/// so a removal reaches a computer nobody happened to write to.
///
/// Waking from sleep lets the kept connections go (the other computers gave them up meanwhile,
/// and a letter would wait on one until it timed out) and asks at every look for a while, since
/// the network takes a few seconds to come back. The asking runs beside the looks, so a sleep
/// while it waits on a computer that is away is noticed too. `clock` is the wall clock.
pub(super) async fn retry_loop(inner: Weak<Inner>, clock: impl Fn() -> SystemTime) {
    let mut synced = Instant::now();
    let mut tried = Instant::now();
    let mut trying: Option<JoinHandle<()>> = None;
    let mut woke: Option<Instant> = None;
    loop {
        let looked = clock();
        let Some((notify, wait_for)) = inner.upgrade().map(|i| {
            let trying_busy = trying.as_ref().is_some_and(|asking| !asking.is_finished());
            let wait = if trying_busy {
                LOOK_EVERY
            } else if woke.is_some_and(|at| at.elapsed() < RETRY_EVERY) && i.next_retry_wait() > LOOK_EVERY {
                LOOK_EVERY
            } else {
                let raw = i.next_retry_wait().min(LOOK_EVERY);
                if raw.is_zero() && tried.elapsed() < Duration::from_millis(25) {
                    Duration::from_millis(25)
                } else {
                    raw
                }
            };
            (i.retry_notify.clone(), wait)
        }) else {
            return;
        };
        if !wait_for.is_zero() {
            tokio::select! {
                () = tokio::time::sleep(wait_for) => {}
                () = notify.notified() => {}
            }
        }
        let Some(inner) = inner.upgrade() else { return };
        if slept(looked, clock()) {
            tracing::info!("the computer woke up: connecting to the others again");
            inner.let_go();
            inner.backoff_clear();
            woke = Some(Instant::now());
            // What it asked before the sleep runs out by itself; it asks anew now.
            trying = None;
        }
        if trying.as_ref().is_some_and(|asking| !asking.is_finished()) {
            continue;
        }
        let woke_active = woke.is_some_and(|at| at.elapsed() < RETRY_EVERY);
        let due_now = inner.next_retry_wait().is_zero();
        if !due_now && !woke_active && synced.elapsed() < RESYNC_EVERY {
            continue;
        }
        if synced.elapsed() >= RESYNC_EVERY {
            synced = Instant::now();
            inner.clone().hello_all();
        }
        if due_now || woke_active {
            tried = Instant::now();
            trying = Some(tokio::spawn(async move { inner.retry().await }));
        }
    }
}

/// Whether the wall clock went on much longer than a look takes: timers stop while the computer sleeps.
fn slept(before: SystemTime, now: SystemTime) -> bool {
    now.duration_since(before).is_ok_and(|passed| passed > 2 * LOOK_EVERY)
}

#[cfg(test)]
mod tests {
    use super::super::Node;
    use super::super::testing::until;
    use super::*;
    use crate::types::Connector;
    use crate::wire;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn a_look_that_comes_much_later_than_planned_means_the_computer_slept() {
        let before = SystemTime::now();
        assert!(!slept(before, before + LOOK_EVERY + Duration::from_secs(2)), "a look a little late");
        assert!(slept(before, before + Duration::from_hours(8)));
        assert!(!slept(before, before - Duration::from_hours(1)), "the clock was set back");
    }

    #[tokio::test]
    async fn a_sleep_while_it_still_asks_a_computer_that_is_away_is_noticed() {
        let root = std::env::temp_dir().join(format!("codync-network-nap-{}", wire::random_hex(8)));
        let (desk, _) = Node::start(&root.join("desk"), &Connector::Private).await.expect("desk starts");
        desk.create("desk").expect("a network");
        let (away, _) = Node::start(&root.join("away"), &Connector::Private).await.expect("away starts");
        away.join(&desk.invite().expect("an invite"), "away").await.expect("joined");
        let (laptop, _) = Node::start(&root.join("laptop"), &Connector::Private).await.expect("laptop starts");
        laptop.join(&desk.invite().expect("an invite"), "laptop").await.expect("joined");
        laptop.peers().await.expect("the laptop knows both");
        let away_id = away.id();
        assert!(laptop.inner.others().contains(&away_id));
        away.shutdown().await;
        laptop.inner.let_go();
        // Connecting to it takes as long as the test.
        let dialing = locked(&laptop.inner.dialing).entry(away_id).or_default().clone();
        let dial = dialing.lock().await;

        let naps = Arc::new(AtomicU64::new(0));
        let clock = {
            let naps = naps.clone();
            move || SystemTime::now() + Duration::from_hours(naps.load(Ordering::Relaxed))
        };
        let looks = tokio::spawn(retry_loop(Arc::downgrade(&laptop.inner), clock));
        tokio::task::yield_now().await;
        naps.store(1, Ordering::Relaxed);
        // The map, this test and the retry that waits for it hold it.
        let asks = || Arc::strong_count(&dialing) == 3 && laptop.inner.open(desk.id()).is_some();
        until("it asks the computer that is away", asks).await;
        // Under the away computer's id, so no other connection takes its place.
        let kept = laptop.inner.open(desk.id()).expect("a connection");
        locked(&laptop.inner.conns).insert(away_id, kept);

        naps.store(2, Ordering::Relaxed);
        until("the kept connections to go", || !locked(&laptop.inner.conns).contains_key(&away_id)).await;

        looks.abort();
        drop(dial);
        desk.shutdown().await;
        laptop.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn backoff_schedule_respects_steps_and_jitter_bounds() {
        let expected_secs = [2.0_f64, 5.0, 15.0, 30.0, 60.0, 60.0, 60.0];
        for (failures, &base) in expected_secs.iter().enumerate() {
            let f = u32::try_from(failures).unwrap();
            let low = compute_backoff_delay(f, -1.0);
            let mid = compute_backoff_delay(f, 0.0);
            let high = compute_backoff_delay(f, 1.0);
            assert_eq!(low, Duration::from_secs_f64(base * 0.8));
            assert_eq!(mid, Duration::from_secs_f64(base));
            assert_eq!(high, Duration::from_secs_f64(base * 1.2));
        }
    }

    #[tokio::test]
    async fn backoff_resets_on_success_and_notify_wakes_immediately() {
        let root = std::env::temp_dir().join(format!("codync-network-backoff-{}", wire::random_hex(8)));
        let (node, _) = Node::start(&root, &Connector::Private).await.expect("node starts");
        node.create("desk").expect("network");
        let peer = crate::workspace::random_endpoint_id();
        let now = Instant::now();
        let d0 = node.inner.backoff_record_failure_with(peer, now, 0.0);
        let d1 = node.inner.backoff_record_failure_with(peer, now, 0.0);
        assert_eq!(d0, Duration::from_secs(2));
        assert_eq!(d1, Duration::from_secs(5));
        assert!(!node.inner.backoff_due(peer, now + Duration::from_secs(1)));
        node.inner.backoff_reset(peer);
        assert!(node.inner.backoff_due(peer, now));

        // retry_loop is idle on its 30s timer (`due_peers` empty); queuing for an unreachable
        // peer must wake retry_loop immediately via notify_retry rather than waiting 30s.
        let unreachable_peer = crate::workspace::random_endpoint_id();
        let env = Envelope {
            id: "env-wake-1".into(),
            from: "a@desk".parse().unwrap(),
            to: "b@other".parse().unwrap(),
            body: "hi".into(),
            sent_at: wire::now_ms(),
            wake: true,
            reply_to: None,
            hops: 0,
            meta: None,
        };
        node.inner.queue(unreachable_peer, env).expect("queued");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if locked(&node.inner.peer_backoff).contains_key(&unreachable_peer) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("notify_retry wakes retry_loop immediately");

        node.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }
}
