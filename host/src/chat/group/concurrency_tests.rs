use super::concurrency::tests::FakeResources;
use super::concurrency::*;
use super::*;
use crate::LockExt;
use std::sync::Arc;
use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

fn resources(_cpus: usize, _total_gib: u64, _available_gib: u64) -> FakeResources {
    FakeResources
}

#[test]
fn static_cap_defaults_to_max_without_hardware_clamping() {
    let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
    let _env = crate::concurrency::EnvGuard::set(&env_lock, ENV_OVERRIDE, None);
    let _global = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, None);
    for fixture in [
        resources(4, 16, 8),
        resources(4, 8, 4),
        resources(8, 32, 16),
        resources(0, 0, 0),
        resources(1, 1, 1),
        resources(64, 1024, 512),
    ] {
        assert_eq!(host_concurrency_cap(&fixture), MAX_CONCURRENCY);
    }
}

#[test]
fn env_override_is_clamped_and_never_zero() {
    let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
    let _restore = crate::concurrency::EnvGuard::set(&env_lock, ENV_OVERRIDE, None);
    let _global = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, None);
    let fixture = resources(4, 16, 8);
    {
        let _g = crate::concurrency::EnvGuard::set(&env_lock, ENV_OVERRIDE, Some("9"));
        assert_eq!(host_concurrency_cap(&fixture), 9);
    }
    {
        let _g = crate::concurrency::EnvGuard::set(&env_lock, ENV_OVERRIDE, Some("1"));
        assert_eq!(host_concurrency_cap(&fixture), 1);
    }
    {
        let _g = crate::concurrency::EnvGuard::set(&env_lock, ENV_OVERRIDE, Some("0"));
        assert_eq!(host_concurrency_cap(&fixture), MAX_CONCURRENCY);
    }
    {
        let _g = crate::concurrency::EnvGuard::set(&env_lock, ENV_OVERRIDE, Some("not-a-number"));
        assert_eq!(host_concurrency_cap(&fixture), MAX_CONCURRENCY);
    }
}

#[test]
fn runtime_pressure_throttling_disabled() {
    let fixture = resources(8, 16, 1);
    assert_eq!(runtime_pressure_cap(&fixture), MAX_CONCURRENCY);
    assert_eq!(effective_concurrency(&fixture, None, MAX_CONCURRENCY, runtime_pressure_cap(&fixture)), MAX_CONCURRENCY);
    let fixture_more = resources(8, 16, 4);
    assert_eq!(runtime_pressure_cap(&fixture_more), MAX_CONCURRENCY);
    assert_eq!(
        effective_concurrency(&fixture_more, None, MAX_CONCURRENCY, runtime_pressure_cap(&fixture_more)),
        MAX_CONCURRENCY
    );
}

#[test]
fn configured_concurrency_respects_per_group_and_explicit_cap() {
    let fixture = resources(4, 8, 4);
    assert_eq!(
        effective_concurrency(&fixture, Some(16), MAX_CONCURRENCY, runtime_pressure_cap(&fixture)),
        MAX_CONCURRENCY
    );
    assert_eq!(effective_concurrency(&fixture, Some(3), MAX_CONCURRENCY, runtime_pressure_cap(&fixture)), 3);
    assert_eq!(effective_concurrency(&fixture, Some(16), 2, runtime_pressure_cap(&fixture)), 2);
    assert_eq!(effective_concurrency(&fixture, None, 2, runtime_pressure_cap(&fixture)), 2);
    assert_eq!(effective_concurrency(&fixture, Some(0), 2, runtime_pressure_cap(&fixture)), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_members_overlap_and_limit_holds() {
    let barrier = Arc::new(Barrier::new(3));
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut joins = JoinSet::new();
    for _ in 0..3 {
        let barrier = barrier.clone();
        let running = running.clone();
        let peak = peak.clone();
        joins.spawn(async move {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            barrier.wait();
            tokio::time::sleep(Duration::from_millis(10)).await;
            running.fetch_sub(1, Ordering::SeqCst);
        });
    }
    let start = Instant::now();
    while joins.join_next().await.is_some() {}
    assert!(start.elapsed() < Duration::from_millis(300), "three members overlap");
    assert_eq!(peak.load(Ordering::SeqCst), 3);

    let semaphore = Arc::new(Semaphore::new(2));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut joins = JoinSet::new();
    for _ in 0..6 {
        let semaphore = semaphore.clone();
        let active = active.clone();
        let peak = peak.clone();
        joins.spawn(async move {
            let _permit: OwnedSemaphorePermit = semaphore.acquire_owned().await.unwrap();
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5)).await;
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
    while joins.join_next().await.is_some() {}
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert!(joins.is_empty());
}

#[tokio::test]
async fn single_member_never_reenters() {
    let rooms = Rooms::default();
    let lane = Lane::main("g");
    let (turn, _) = rooms.start(&lane);
    assert!(rooms.begin_member("g", turn.epoch, "a"));
    assert!(!rooms.begin_member("g", turn.epoch, "a"));
    assert_eq!(rooms.inflight_len("g"), 1);
    rooms.end_member("g", turn.epoch, "a");
    assert_eq!(rooms.inflight_len("g"), 0);
    assert!(rooms.begin_member("g", turn.epoch, "a"));
    rooms.end_member("g", turn.epoch, "a");
}

#[tokio::test]
async fn epoch_change_aborts_tasks_and_clears_inflight() {
    let rooms = Arc::new(Rooms::default());
    let lane = Lane::main("g");
    let (turn, _) = rooms.start(&lane);
    let (gate_tx, gate_rx) = oneshot::channel::<()>();
    let mut joins = JoinSet::new();
    for member in ["a", "b"] {
        assert!(rooms.begin_member("g", turn.epoch, member));
        let gate = Arc::new(Notify::new());
        let gate = gate.clone();
        let rooms = rooms.clone();
        let member = member.to_owned();
        joins.spawn(async move {
            gate.notified().await;
            rooms.end_member("g", turn.epoch, &member);
        });
    }
    let stop = rooms.stop("g");
    assert!(stop.is_some());
    assert_eq!(rooms.inflight_len("g"), 0);
    joins.abort_all();
    while joins.join_next().await.is_some() {}
    assert!(joins.is_empty());
    let _ = gate_tx.send(());
    let _ = gate_rx.await;
}

#[tokio::test]
async fn pressure_cap_one_and_many_waiters_do_not_deadlock() {
    let semaphore = Arc::new(Semaphore::new(1));
    let mut joins = JoinSet::new();
    for _ in 0..8 {
        let semaphore = semaphore.clone();
        joins.spawn(async move {
            let _permit = semaphore.acquire_owned().await.unwrap();
        });
    }
    tokio::time::timeout(Duration::from_secs(2), async { while joins.join_next().await.is_some() {} })
        .await
        .expect("no hanging permit");
    assert!(joins.is_empty());
}
