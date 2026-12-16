use super::folder_guard::canonicalize_folder;
use super::governor::{BackpressureState, GovernorConfig};
use super::probe::{
    LiveSystemProbe, SystemProbe, SystemSnapshot, hardware_cap, parse_meminfo, parse_proc_loadavg, parse_psi,
};
use super::*;
use crate::LockExt;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct MockProbe {
    snapshot: Mutex<SystemSnapshot>,
}

impl MockProbe {
    fn new(snapshot: SystemSnapshot) -> Arc<Self> {
        Arc::new(Self { snapshot: Mutex::new(snapshot) })
    }

    fn set(&self, snapshot: SystemSnapshot) {
        *self.snapshot.locked() = snapshot;
    }
}

impl SystemProbe for MockProbe {
    fn sample(&self) -> SystemSnapshot {
        self.snapshot.locked().clone()
    }
}

fn snap(cpus: usize, total_gib: u64) -> SystemSnapshot {
    SystemSnapshot { logical_cpus: cpus, total_ram_bytes: total_gib * GIB, ..SystemSnapshot::default() }
}

fn fast_config() -> GovernorConfig {
    GovernorConfig {
        probe_ttl: Duration::ZERO,
        drop_debounce: Duration::from_secs(3),
        recovery_cooldown: Duration::from_secs(20),
        rise_debounce: Duration::from_secs(10),
        step_up_interval: Duration::from_secs(15),
        backpressure_window: Duration::from_mins(1),
        backpressure_cooldown: Duration::from_secs(30),
        wait_recheck_interval: Duration::from_millis(20),
        honor_env_overrides: false,
    }
}

#[test]
fn macos_vm_pressure_levels_and_reclaimable_cache_immunity() {
    // Normal kernel VM pressure (1) with `available_ram_bytes: None` (no vm_stat cache false alarm)
    // keeps full normal pressure even on high-cache hosts.
    let normal = SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(10, 64) };
    assert_eq!(classify_pressure(&normal), PressureLevel::Normal);

    let warn = SystemSnapshot { macos_vm_pressure_level: Some(2), ..snap(10, 64) };
    assert_eq!(classify_pressure(&warn), PressureLevel::High);

    let critical = SystemSnapshot { macos_vm_pressure_level: Some(4), ..snap(10, 64) };
    assert_eq!(classify_pressure(&critical), PressureLevel::Critical);

    // CPU loadavg levels normalized per logical CPU.
    let load_elevated = SystemSnapshot { macos_vm_pressure_level: Some(1), load_avg_1m: Some(20.0), ..snap(10, 64) };
    assert_eq!(classify_pressure(&load_elevated), PressureLevel::Elevated);
    let load_high = SystemSnapshot { macos_vm_pressure_level: Some(1), load_avg_1m: Some(40.0), ..snap(10, 64) };
    assert_eq!(classify_pressure(&load_high), PressureLevel::High);
    let load_crit = SystemSnapshot { macos_vm_pressure_level: Some(1), load_avg_1m: Some(80.0), ..snap(10, 64) };
    assert_eq!(classify_pressure(&load_crit), PressureLevel::Critical);

    // Swap pressure escalates cleanly even when VM pressure level hasn't jumped yet.
    let swap_high = SystemSnapshot {
        macos_vm_pressure_level: Some(1),
        swap_used_bytes: Some(9 * GIB),
        swap_total_bytes: Some(10 * GIB),
        ..snap(8, 16)
    };
    assert_eq!(classify_pressure(&swap_high), PressureLevel::High);

    let swap_critical = SystemSnapshot {
        macos_vm_pressure_level: Some(1),
        swap_used_bytes: Some(10 * GIB),
        swap_total_bytes: Some(10 * GIB),
        ..snap(8, 16)
    };
    assert_eq!(classify_pressure(&swap_critical), PressureLevel::Critical);
}

#[test]
fn linux_meminfo_psi_and_loadavg_fixtures() {
    let mem = "\
MemTotal:       16777216 kB
MemFree:          512000 kB
MemAvailable:    8388608 kB
SwapTotal:       4194304 kB
SwapFree:        3145728 kB
";
    let parsed = parse_meminfo(mem);
    assert_eq!(parsed.total, Some(16 * GIB));
    assert_eq!(parsed.available, Some(8 * GIB));
    assert_eq!(parsed.swap_total, Some(4 * GIB));
    assert_eq!(parsed.swap_used, Some(GIB));

    let mem_psi = parse_psi(
        "some avg10=12.50 avg60=6.00 avg300=2.00 total=100\nfull avg10=1.25 avg60=0.50 avg300=0.10 total=20\n",
    );
    assert_eq!(mem_psi.some_avg10, Some(12.50));
    assert_eq!(mem_psi.full_avg10, Some(1.25));

    let cpu_psi = parse_psi("some avg10=32.00 avg60=10.00 avg300=5.00 total=400\n");
    assert_eq!(cpu_psi.some_avg10, Some(32.00));
    assert_eq!(cpu_psi.full_avg10, None);

    assert_eq!(parse_proc_loadavg("3.42 2.80 1.90 2/415 12345\n"), Some(3.42));

    let elevated = SystemSnapshot {
        available_ram_bytes: parsed.available,
        swap_used_bytes: parsed.swap_used,
        swap_total_bytes: parsed.swap_total,
        psi_memory_some_avg10: mem_psi.some_avg10,
        psi_memory_full_avg10: mem_psi.full_avg10,
        psi_cpu_some_avg10: cpu_psi.some_avg10,
        ..snap(8, 16)
    };
    assert_eq!(classify_pressure(&elevated), PressureLevel::Elevated);

    // Missing PSI gracefully defaults to None without false pressure.
    let no_psi = SystemSnapshot { available_ram_bytes: Some(8 * GIB), ..snap(8, 16) };
    assert_eq!(classify_pressure(&no_psi), PressureLevel::Normal);

    // Low Linux MemAvailable drops to Critical.
    let low_mem = SystemSnapshot { available_ram_bytes: Some(1_000 * 1024 * 1024), ..snap(8, 16) };
    assert_eq!(classify_pressure(&low_mem), PressureLevel::Critical);
}

#[test]
fn other_platform_snapshot_degrades_safely_and_hardware_cap_clamps() {
    assert_eq!(classify_pressure(&snap(4, 16)), PressureLevel::Normal);
    assert_eq!(hardware_cap(&snap(0, 0)), 1);
    assert_eq!(hardware_cap(&snap(4, 16)), 4);
    assert_eq!(hardware_cap(&snap(4, 8)), 2);
    assert_eq!(hardware_cap(&snap(64, 512)), MAX_CONCURRENCY);
}

#[test]
fn smooth_stepping_fast_fall_debounce_and_slow_rise_cooldown() {
    let probe = MockProbe::new(SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(8, 32) });
    let gov = Governor::with_probe(probe.clone(), fast_config());
    let t0 = Instant::now();

    assert_eq!(gov.current_budget_at(t0), 8);

    // Transient High pressure shorter than drop_debounce (3s) does not thrash.
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(2), ..snap(8, 32) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(1)), 8);
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(2)), 8);
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(8, 32) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(3)), 8);

    // Sustained High past drop_debounce (3s) drops to half (4).
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(2), ..snap(8, 32) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(10)), 8);
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(13)), 4);

    // Critical pressure drops to 1 immediately without waiting for drop_debounce.
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(4), ..snap(8, 32) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(14)), 1);

    // Returns to Normal at t=15s, but recovery_cooldown (20s from t=14s => t=34s) holds budget at 1.
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(8, 32) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(20)), 1);
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(33)), 1);

    // Cooldown ends at t=34s, rise_debounce=10s begins -> first +1 step at t=44s.
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(34)), 1);
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(43)), 1);
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(44)), 2);

    // Subsequent step-ups advance strictly +1 per step_up_interval (15s).
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(58)), 2);
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(59)), 3);
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(74)), 4);
}

#[test]
fn upstream_429_and_usage_limit_backpressure_shrinks_and_recovers() {
    let probe = MockProbe::new(snap(8, 32));
    let gov = Governor::with_probe(probe, fast_config());
    let t0 = Instant::now();

    assert_eq!(gov.current_budget_at(t0), 8);

    // First 429 contracts immediately to Mild (5).
    gov.record_backpressure_at(BackpressureKind::RateLimit, "claude", t0 + Duration::from_secs(1));
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(1)), 5);

    // UsageLimit contracts to Moderate (4).
    gov.record_backpressure_at(BackpressureKind::UsageLimit, "claude", t0 + Duration::from_secs(2));
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(2)), 4);

    // Second UsageLimit contracts immediately to Severe (1).
    gov.record_backpressure_at(BackpressureKind::UsageLimit, "codex", t0 + Duration::from_secs(3));
    let st = gov.status_at(t0 + Duration::from_secs(3));
    assert_eq!(st.backpressure, BackpressureState::Severe);
    assert_eq!(st.auto_budget, 1);

    // After 60s window expires (t=64s) and cooldown ends (t=33s), target returns to 8 and slowly steps up.
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(64)), 1);
    let st_clear = gov.status_at(t0 + Duration::from_secs(64));
    assert_eq!(st_clear.backpressure, BackpressureState::None);
    // rise_debounce (10s) from t=64s -> steps 1 -> 2 at t=74s.
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(74)), 2);
}

#[test]
fn p0_never_starves_under_critical_pressure_and_p3_yields() {
    let probe = MockProbe::new(SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(8, 32) });
    let gov = Governor::with_probe(probe.clone(), fast_config());
    let t0 = Instant::now();

    // Start a P3 Routine while system is Normal.
    let p3_running =
        gov.try_acquire_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, t0).expect("P3 runs when idle");

    // Pressure jumps to Critical (budget drops to 1).
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(4), ..snap(8, 32) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(1)), 1);

    // New P3 and P2 and P1 cannot enter while budget is 1 and occupied.
    assert!(
        gov.try_acquire_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(1)).is_none()
    );
    assert!(
        gov.try_acquire_at(Priority::P2CrossBot, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(1)).is_none()
    );
    assert!(
        gov.try_acquire_at(Priority::P1Interactive, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(1))
            .is_none()
    );

    // P0 foreground STILL acquires its guaranteed 1 floor slot immediately despite P3 holding the slot!
    let p0 = gov
        .try_acquire_at(Priority::P0Foreground, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(1))
        .expect("P0 must never starve");
    // A second P0 must wait since P0 already has 1 active and budget is 1.
    assert!(
        gov.try_acquire_at(Priority::P0Foreground, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(1))
            .is_none()
    );

    drop(p0);
    drop(p3_running);

    // Even when idle at Critical, P3 and P2 yield completely (tier_cap == 0) while P0/P1 can run.
    assert!(
        gov.try_acquire_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(2)).is_none()
    );
    assert!(
        gov.try_acquire_at(Priority::P2CrossBot, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(2)).is_none()
    );
    let p1 = gov
        .try_acquire_at(Priority::P1Interactive, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(2))
        .expect("P1 runs when idle at Critical");
    drop(p1);
}

#[tokio::test]
async fn async_priority_queue_wakes_p0_then_p1_then_p2_then_p3() {
    let probe = MockProbe::new(snap(1, 4));
    let gov = Governor::with_probe(probe, fast_config());

    // Hold the single slot as P0 so all 4 tiers queue deterministically.
    let holder = gov.acquire(Priority::P0Foreground, WorkIsolation::ReadOnlyOrChat).await;
    let order = Arc::new(Mutex::new(Vec::new()));

    let mut handles = Vec::new();
    for (label, prio) in [
        ("p3", Priority::P3Routine),
        ("p2", Priority::P2CrossBot),
        ("p1", Priority::P1Interactive),
        ("p0", Priority::P0Foreground),
    ] {
        let gov_c = gov.clone();
        let order_c = Arc::clone(&order);
        let expected_waiters = handles.len() + 1;
        handles.push(tokio::spawn(async move {
            let permit = gov_c.acquire(prio, WorkIsolation::ReadOnlyOrChat).await;
            order_c.locked().push(label);
            drop(permit);
        }));
        tokio::time::timeout(Duration::from_secs(2), async {
            while gov.status().waiting_count < expected_waiters {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("waiter registered");
    }

    drop(holder);
    for h in handles {
        tokio::time::timeout(Duration::from_secs(2), h).await.expect("join timeout").expect("join ok");
    }
    assert_eq!(*order.locked(), vec!["p0", "p1", "p2", "p3"]);
}

#[tokio::test]
async fn cancelled_high_priority_waiter_unblocks_lower_priority_waiter() {
    let probe = MockProbe::new(snap(1, 4));
    let gov = Governor::with_probe(probe, fast_config());

    let holder = gov.acquire(Priority::P0Foreground, WorkIsolation::ReadOnlyOrChat).await;
    let p0_waiter = tokio::spawn({
        let gov = gov.clone();
        async move {
            let _permit = gov.acquire(Priority::P0Foreground, WorkIsolation::ReadOnlyOrChat).await;
        }
    });
    let p1_waiter = tokio::spawn({
        let gov = gov.clone();
        async move {
            let _permit = gov.acquire(Priority::P1Interactive, WorkIsolation::ReadOnlyOrChat).await;
        }
    });

    tokio::time::timeout(Duration::from_secs(2), async {
        while gov.status().waiting_count < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both waiters registered");

    p0_waiter.abort();
    let _ = p0_waiter.await;
    drop(holder);

    tokio::time::timeout(Duration::from_secs(2), p1_waiter)
        .await
        .expect("P1 must wake after P0 waiter aborted")
        .expect("P1 joined");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_folder_serializes_while_different_folders_and_worktrees_run_concurrently() {
    let base = std::env::temp_dir().join(format!("codync-folder-guard-{}", uuid::Uuid::new_v4()));
    let dir_a = base.join("repo-a");
    let sub_a = dir_a.join("nested");
    let dir_b = base.join("repo-b");
    std::fs::create_dir_all(&sub_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let via_dotdot = sub_a.join("..");
    assert_eq!(canonicalize_folder(&dir_a), canonicalize_folder(&via_dotdot));

    #[cfg(unix)]
    {
        let symlink_a = base.join("repo-a-link");
        std::os::unix::fs::symlink(&dir_a, &symlink_a).unwrap();
        assert_eq!(canonicalize_folder(&dir_a), canonicalize_folder(&symlink_a));
    }

    let probe = MockProbe::new(snap(8, 32));
    let gov = Governor::with_probe(probe, fast_config());

    // 1. Same canonical folder serializes strictly (peak == 1).
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut joins = Vec::new();
    for path in [dir_a.clone(), via_dotdot.clone()] {
        let gov_c = gov.clone();
        let active_c = Arc::clone(&active);
        let peak_c = Arc::clone(&peak);
        joins.push(tokio::spawn(async move {
            let _permit = gov_c.acquire(Priority::P1Interactive, WorkIsolation::SharedFolder(path)).await;
            let now = active_c.fetch_add(1, Ordering::SeqCst) + 1;
            peak_c.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(30)).await;
            active_c.fetch_sub(1, Ordering::SeqCst);
        }));
    }
    for j in joins {
        j.await.unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), 1, "same canonical folder must serialize");

    // 2. Two GitWorktree tasks run concurrently (peak == 2).
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut joins = Vec::new();
    for _ in 0..2 {
        let gov_c = gov.clone();
        let active_c = Arc::clone(&active);
        let peak_c = Arc::clone(&peak);
        let barrier_c = Arc::clone(&barrier);
        joins.push(tokio::spawn(async move {
            let _permit = gov_c.acquire(Priority::P1Interactive, WorkIsolation::GitWorktree).await;
            let now = active_c.fetch_add(1, Ordering::SeqCst) + 1;
            peak_c.fetch_max(now, Ordering::SeqCst);
            barrier_c.wait().await;
            active_c.fetch_sub(1, Ordering::SeqCst);
        }));
    }
    for j in joins {
        j.await.unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), 2, "isolated worktrees run concurrently");

    // 3. Different folders and ReadOnlyOrChat run concurrently (peak == 2), and busy folder A does not
    // head-of-line block folder B.
    let hold_a = gov.acquire(Priority::P1Interactive, WorkIsolation::SharedFolder(dir_a.clone())).await;
    let wait_a = tokio::spawn({
        let gov = gov.clone();
        let dir_a = dir_a.clone();
        async move {
            let _permit = gov.acquire(Priority::P0Foreground, WorkIsolation::SharedFolder(dir_a)).await;
        }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while gov.status().waiting_count < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("dir_a waiter queued");

    let hold_b = tokio::time::timeout(
        Duration::from_millis(500),
        gov.acquire(Priority::P2CrossBot, WorkIsolation::SharedFolder(dir_b)),
    )
    .await
    .expect("busy dir_a must not head-of-line block dir_b");
    let hold_ro = tokio::time::timeout(
        Duration::from_millis(500),
        gov.acquire(Priority::P1Interactive, WorkIsolation::ReadOnlyOrChat),
    )
    .await
    .expect("ReadOnlyOrChat runs beside SharedFolder");
    assert_eq!(gov.status().active_count, 3);
    drop(hold_ro);
    drop(hold_b);
    drop(hold_a);
    wait_a.await.unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn protocol_null_vs_legacy_and_env_escape_hatches() {
    let env_guard = TEST_ENV_LOCK.locked();
    let _g1 = EnvGuard::set(&env_guard, ENV_GLOBAL_MAX, None);
    let _g2 = EnvGuard::set(&env_guard, ENV_GROUP_MAX, None);

    let probe = MockProbe::new(snap(8, 32));
    let gov = Governor::with_probe(probe, GovernorConfig { honor_env_overrides: true, ..fast_config() });

    assert_eq!(gov.effective_group_limit(None), 8);
    assert_eq!(gov.effective_group_limit(Some(0)), 8);
    assert_eq!(gov.effective_group_limit(Some(3)), 3);
    assert_eq!(gov.effective_group_limit(Some(16)), 8);

    {
        let _global = EnvGuard::set(&env_guard, ENV_GLOBAL_MAX, Some("3"));
        assert_eq!(gov.hardware_cap(), 3);
        assert_eq!(gov.effective_group_limit(None), 3);
        assert_eq!(gov.effective_group_limit(Some(6)), 3);
        assert_eq!(gov.effective_group_limit(Some(2)), 2);
    }
    {
        let _group = EnvGuard::set(&env_guard, ENV_GROUP_MAX, Some("2"));
        assert_eq!(gov.hardware_cap(), 8);
        assert_eq!(gov.group_hardware_cap(), 2);
        assert_eq!(gov.effective_group_limit(None), 2);
    }
    {
        let _bad_zero = EnvGuard::set(&env_guard, ENV_GLOBAL_MAX, Some("0"));
        assert_eq!(gov.hardware_cap(), 8, "0 env override must be ignored");
    }
    {
        let _bad_str = EnvGuard::set(&env_guard, ENV_GROUP_MAX, Some("not-a-number"));
        assert_eq!(gov.group_hardware_cap(), 8, "invalid env override must be ignored");
    }
}

#[test]
fn can_dispatch_work_respects_auto_budget_tiers_and_folder_leases() {
    let probe = MockProbe::new(snap(4, 16));
    let gov = Governor::with_probe(probe.clone(), fast_config());
    let t0 = Instant::now();

    let dir_a = std::env::temp_dir().join("codync-dispatch-guard-a");
    let iso_a = WorkIsolation::SharedFolder(dir_a.clone());
    let iso_wt = WorkIsolation::GitWorktree;

    let lease_a = gov.try_acquire_at(Priority::P1Interactive, &iso_a, t0).expect("lease a");
    // Same folder is denied for all priorities while leased.
    assert!(!gov.can_dispatch_work_at(Priority::P0Foreground, &iso_a, None, 0, t0));
    // Worktree is allowed while 1/4 budget is used.
    assert!(gov.can_dispatch_work_at(Priority::P1Interactive, &iso_wt, None, 0, t0));
    assert!(gov.can_dispatch_work_at(Priority::P1Interactive, &iso_wt, None, 2, t0));
    assert!(!gov.can_dispatch_work_at(Priority::P1Interactive, &iso_wt, None, 3, t0));

    // Under Critical pressure, P3 yields (false) even with legacy max_threads: Some(3), while P0 stays true.
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(4), ..snap(4, 16) });
    assert!(!gov.can_dispatch_work_at(Priority::P3Routine, &iso_wt, Some(3), 0, t0 + Duration::from_secs(1)));
    assert!(gov.can_dispatch_work_at(Priority::P0Foreground, &iso_wt, Some(3), 0, t0 + Duration::from_secs(1)));

    drop(lease_a);
    assert!(gov.can_dispatch_work_at(Priority::P0Foreground, &iso_a, None, 0, t0 + Duration::from_secs(2)));
}

#[test]
fn status_serializes_expected_camel_case_fields_and_live_probe_succeeds() {
    let env_guard = TEST_ENV_LOCK.locked();
    let _g1 = EnvGuard::set(&env_guard, ENV_GLOBAL_MAX, None);
    let _g2 = EnvGuard::set(&env_guard, ENV_GROUP_MAX, None);

    let gov = Governor::new();
    let status = gov.status();
    let json = serde_json::to_value(&status).expect("status json");
    assert!(json["hardwareCap"].as_u64().unwrap() >= 1);
    assert!(json["autoBudget"].as_u64().unwrap() >= 1);
    assert!(json["targetBudget"].as_u64().unwrap() >= 1);
    assert_eq!(json["activeCount"], 0);
    assert_eq!(json["activeByPriority"], serde_json::json!({"p0": 0, "p1": 0, "p2": 0, "p3": 0}));
    assert_eq!(json["waitingCount"], 0);
    assert_eq!(json["activeFolderLeases"], 0);
    assert_eq!(json["inCooldown"], false);
    assert!(json.get("envOverride").is_none());

    let live = LiveSystemProbe.sample();
    assert!(live.logical_cpus >= 1);
    assert!(live.total_ram_bytes > 0);
    #[cfg(target_os = "macos")]
    {
        assert!(live.macos_vm_pressure_level.is_some());
        assert!(live.available_ram_bytes.is_none());
    }
}

#[tokio::test]
async fn api_concurrency_status_rpc_returns_readonly_governor_snapshot() {
    let hub = crate::chat::calls::context::tests::hub();
    let res =
        crate::api::dispatch(&hub, &crate::api::devices::Caller::Local, "concurrencyStatus", serde_json::json!({}))
            .await
            .expect("concurrencyStatus rpc");
    assert!(res["hardwareCap"].as_u64().unwrap() >= 1);
    assert!(res["autoBudget"].as_u64().unwrap() >= 1);
    assert_eq!(res["activeCount"], 0);
    assert!(res["pressure"].is_string());
    assert!(res["backpressure"].is_string());
}

#[test]
fn canonicalize_folder_unifies_single_segment_nonexistent_relative_and_absolute_paths() {
    let cwd = std::env::current_dir().expect("cwd");
    let unique = format!("codync-nonexistent-rel-{}", uuid::Uuid::new_v4());
    let rel = std::path::Path::new(&unique);
    let abs = cwd.join(&unique);
    assert_eq!(canonicalize_folder(rel), canonicalize_folder(&abs));

    let dot_rel = std::path::Path::new(".").join(&unique).join("sub").join("..").join("leaf");
    let dot_abs = cwd.join(&unique).join("leaf");
    assert_eq!(canonicalize_folder(&dot_rel), canonicalize_folder(&dot_abs));

    assert_eq!(
        WorkIsolation::SharedFolder(rel.to_path_buf()).shared_folder_key(),
        WorkIsolation::SharedFolder(abs).shared_folder_key(),
    );
}

#[test]
fn poll_recovery_wake_bots_wakes_deferred_bots_after_backpressure_and_pressure_recovery() {
    let probe = MockProbe::new(SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(8, 32) });
    let gov = Governor::with_probe(probe.clone(), fast_config());
    let t0 = Instant::now();

    assert_eq!(gov.current_budget_at(t0), 8);

    // 1. Severe backpressure defers a bot and must not wake during cooldown.
    gov.record_backpressure_at(BackpressureKind::UsageLimit, "claude", t0 + Duration::from_secs(1));
    gov.record_backpressure_at(BackpressureKind::UsageLimit, "claude", t0 + Duration::from_secs(1));
    gov.note_waiting_bot("bot-bp");
    assert!(gov.has_waiting_bots());
    assert!(gov.poll_recovery_wake_bots_at(t0 + Duration::from_secs(10)).is_empty(), "still in cooldown");

    // Once backpressure window (60s) and cooldown (30s) expire, recovery watcher wakes waiting bot.
    let woken = gov.poll_recovery_wake_bots_at(t0 + Duration::from_secs(62));
    assert_eq!(woken, vec!["bot-bp".to_owned()]);
    assert!(!gov.has_waiting_bots());

    // 2. Pressure drop Critical -> Normal wakes waiting bot once cooldown + rise_debounce pass.
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(4), ..snap(8, 32) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(63)), 1);
    gov.note_waiting_bot("bot-press");
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(8, 32) });
    // Even if pressure dropped immediately at t=64, check recovery wake triggers when pressure improves.
    let woken_pressure = gov.poll_recovery_wake_bots_at(t0 + Duration::from_secs(64));
    assert_eq!(woken_pressure, vec!["bot-press".to_owned()]);
}

#[test]
fn can_dispatch_work_treats_zero_max_threads_as_auto_and_enforces_env_cap_on_legacy_positive() {
    let env_guard = TEST_ENV_LOCK.locked();
    let _g1 = EnvGuard::set(&env_guard, ENV_GLOBAL_MAX, None);

    let probe = MockProbe::new(snap(8, 32));
    let gov = Governor::with_probe(probe, GovernorConfig { honor_env_overrides: true, ..fast_config() });
    let t0 = Instant::now();
    let wt = WorkIsolation::GitWorktree;

    {
        let _cap = EnvGuard::set(&env_guard, ENV_GLOBAL_MAX, Some("2"));
        assert!(gov.can_dispatch_work_at(Priority::P1Interactive, &wt, Some(0), 1, t0));
        assert!(!gov.can_dispatch_work_at(Priority::P1Interactive, &wt, Some(0), 2, t0));
        assert!(gov.can_dispatch_work_at(Priority::P1Interactive, &wt, Some(5), 1, t0));
        assert!(!gov.can_dispatch_work_at(Priority::P1Interactive, &wt, Some(5), 2, t0));
    }
}

#[test]
fn note_waiting_bot_if_epoch_rejects_stale_epoch_atomically() {
    let probe = MockProbe::new(SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(2, 16) });
    let gov = Governor::with_probe(probe.clone(), fast_config());
    let t0 = Instant::now();

    let p1 = gov.try_acquire_at(Priority::P1Interactive, &WorkIsolation::ReadOnlyOrChat, t0).expect("slot 1");
    let ep0 = gov.recovery_epoch();
    assert!(gov.note_waiting_bot_if_epoch("bot-a", ep0));
    assert_eq!(gov.take_waiting_bots(), vec!["bot-a".to_owned()]);

    // Dropping an active slot advances recovery_epoch; stale expected_epoch must be rejected without enqueuing.
    let ep1 = gov.recovery_epoch();
    drop(p1);
    assert!(!gov.note_waiting_bot_if_epoch("bot-race", ep1));
    assert!(!gov.has_waiting_bots());

    // Matching current epoch registers cleanly.
    let ep2 = gov.recovery_epoch();
    assert!(gov.note_waiting_bot_if_epoch("bot-race", ep2));
    assert_eq!(gov.take_waiting_bots(), vec!["bot-race".to_owned()]);

    // Budget step-up recovery also invalidates a stale snapshot epoch.
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(4), ..snap(4, 16) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(1)), 1);
    let ep_low = gov.recovery_epoch();
    probe.set(SystemSnapshot { macos_vm_pressure_level: Some(1), ..snap(4, 16) });
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(21)), 1);
    assert_eq!(gov.current_budget_at(t0 + Duration::from_secs(31)), 2);
    assert!(!gov.note_waiting_bot_if_epoch("bot-step-up", ep_low));
    assert!(!gov.has_waiting_bots());
}

#[test]
fn high_pressure_allows_single_idle_p3_routine_without_starvation_while_yielding_to_active_work() {
    // On macOS, transient 1-minute CPU loadavg spikes can keep PressureLevel at High for 30s+ even
    // when RAM/swap and API limits are healthy; P3Routine must yield to active work without starving at 0.
    let probe =
        MockProbe::new(SystemSnapshot { macos_vm_pressure_level: Some(1), load_avg_1m: Some(45.0), ..snap(10, 64) });
    let gov = Governor::with_probe(probe.clone(), fast_config());
    let t0 = Instant::now();

    assert!(gov.can_dispatch_work_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, None, 0, t0));
    let p3 = gov
        .try_acquire_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, t0)
        .expect("idle High CPU loadavg must still allow one P3Routine slot");

    // Second P3Routine waits; any active P0/P1/P2 blocks P3Routine completely.
    assert!(!gov.can_dispatch_work_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, None, 0, t0));
    drop(p3);

    let p1 = gov
        .try_acquire_at(Priority::P1Interactive, &WorkIsolation::ReadOnlyOrChat, t0)
        .expect("P1Interactive enters under High loadavg");
    assert!(!gov.can_dispatch_work_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, None, 0, t0));
    drop(p1);

    let p0 = gov
        .try_acquire_at(Priority::P0Foreground, &WorkIsolation::ReadOnlyOrChat, t0)
        .expect("P0Foreground enters under High loadavg");
    assert!(
        gov.try_acquire_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, t0).is_none(),
        "P3Routine yields whenever foreground P0 is active"
    );
    drop(p0);

    // Moderate/Severe API backpressure and Critical host pressure still shed P3Routine to 0 even when idle.
    gov.record_backpressure_at(BackpressureKind::UsageLimit, "claude", t0 + Duration::from_secs(1));
    assert!(
        gov.try_acquire_at(Priority::P3Routine, &WorkIsolation::ReadOnlyOrChat, t0 + Duration::from_secs(1)).is_none(),
        "UsageLimit backpressure still pauses P3Routine even when idle"
    );
}
