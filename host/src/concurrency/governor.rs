//! Host-wide adaptive concurrency governor with smooth stepping, upstream backpressure,
//! 4-tier priority admission, and same-folder serialization.

use super::folder_guard::WorkIsolation;
use super::probe::{
    LiveSystemProbe, MAX_CONCURRENCY, MIN_CONCURRENCY, PressureLevel, SystemProbe, SystemSnapshot, classify_pressure,
    hardware_cap, target_for_pressure,
};
use crate::LockExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const ENV_GLOBAL_MAX: &str = "CODYNC_MAX_CONCURRENCY";
pub const ENV_GROUP_MAX: &str = "CODYNC_MAX_GROUP_CONCURRENCY";

/// Parses a positive concurrency override from text, clamping it to `1..=16`.
pub fn parse_env_cap_str(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<usize>().ok().filter(|&n| n > 0).map(|n| n.clamp(MIN_CONCURRENCY, MAX_CONCURRENCY))
}

/// Reads a concurrency override environment variable, warning on invalid non-empty values.
pub(crate) fn read_env_cap(var: &str) -> Option<usize> {
    let raw = std::env::var(var).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = parse_env_cap_str(trimmed);
    if parsed.is_none() {
        tracing::warn!(variable = var, value = trimmed, "invalid concurrency override ignored");
    }
    parsed
}

/// Scheduling priority tiers for host-wide work. Lower discriminant = higher priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Priority {
    /// User direct message or explicit `@` / steer. Always guaranteed at least 1 slot.
    P0Foreground = 0,
    /// Normal group turns and interactive background tasks (`add_task`).
    P1Interactive = 1,
    /// Cross-bot `message_bot` requests.
    P2CrossBot = 2,
    /// Scheduled background `Routine` and workflow runs. Yields first under pressure or backpressure.
    P3Routine = 3,
}

impl Priority {
    const fn index(self) -> usize {
        self as usize
    }
}

/// Upstream provider congestion signals fed from agent fallback and error layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackpressureKind {
    RateLimit,
    UsageLimit,
    Overloaded,
}

/// Aggregated upstream backpressure state inside the sliding window / cooldown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackpressureState {
    #[default]
    None,
    Mild,
    Moderate,
    Severe,
}

/// Active slot counts broken down by priority tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PriorityCounts {
    pub p0: usize,
    pub p1: usize,
    pub p2: usize,
    pub p3: usize,
}

/// Lightweight read-only snapshot of the global concurrency governor for API/UI status display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConcurrencyStatus {
    pub hardware_cap: usize,
    pub auto_budget: usize,
    pub target_budget: usize,
    pub active_count: usize,
    pub active_by_priority: PriorityCounts,
    pub waiting_count: usize,
    pub active_folder_leases: usize,
    pub pressure: PressureLevel,
    pub backpressure: BackpressureState,
    pub backpressure_events: usize,
    pub in_cooldown: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_override: Option<usize>,
}

/// Timing and debounce parameters for [`Governor`].
#[derive(Clone, Debug)]
pub struct GovernorConfig {
    pub probe_ttl: Duration,
    pub drop_debounce: Duration,
    pub recovery_cooldown: Duration,
    pub rise_debounce: Duration,
    pub step_up_interval: Duration,
    pub backpressure_window: Duration,
    pub backpressure_cooldown: Duration,
    pub wait_recheck_interval: Duration,
    pub honor_env_overrides: bool,
}

impl Default for GovernorConfig {
    fn default() -> Self {
        Self {
            probe_ttl: Duration::from_secs(2),
            drop_debounce: Duration::from_secs(3),
            recovery_cooldown: Duration::from_secs(20),
            rise_debounce: Duration::from_secs(10),
            step_up_interval: Duration::from_secs(15),
            backpressure_window: Duration::from_mins(1),
            backpressure_cooldown: Duration::from_secs(30),
            wait_recheck_interval: Duration::from_millis(500),
            honor_env_overrides: true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct BackpressureEvent {
    at: Instant,
    kind: BackpressureKind,
}

struct WaiterEntry {
    id: u64,
    priority: Priority,
    folder_key: Option<PathBuf>,
    notify: Arc<Notify>,
}

struct GovernorState {
    initialized: bool,
    last_probe_at: Option<Instant>,
    snapshot: SystemSnapshot,
    pressure: PressureLevel,
    hardware_cap: usize,
    env_override: Option<usize>,
    current_budget: usize,
    target_budget: usize,
    last_drop_at: Option<Instant>,
    last_rise_at: Option<Instant>,
    drop_pending_since: Option<Instant>,
    rise_stable_since: Option<Instant>,
    backpressure_events: VecDeque<BackpressureEvent>,
    last_backpressure_at: Option<Instant>,
    backpressure: BackpressureState,
    active_total: usize,
    active_by_priority: [usize; 4],
    active_folders: HashMap<PathBuf, u64>,
    next_lease_id: u64,
    next_waiter_id: u64,
    waiters: Vec<WaiterEntry>,
    waiting_bots: VecDeque<String>,
    honor_env_overrides: bool,
    recovery_epoch: u64,
    last_wake_epoch: u64,
}

impl GovernorState {
    fn new(honor_env_overrides: bool) -> Self {
        Self {
            initialized: false,
            last_probe_at: None,
            snapshot: SystemSnapshot::default(),
            pressure: PressureLevel::Normal,
            hardware_cap: MIN_CONCURRENCY,
            env_override: None,
            current_budget: MIN_CONCURRENCY,
            target_budget: MIN_CONCURRENCY,
            last_drop_at: None,
            last_rise_at: None,
            drop_pending_since: None,
            rise_stable_since: None,
            backpressure_events: VecDeque::new(),
            last_backpressure_at: None,
            backpressure: BackpressureState::None,
            active_total: 0,
            active_by_priority: [0; 4],
            active_folders: HashMap::new(),
            next_lease_id: 0,
            next_waiter_id: 0,
            waiters: Vec::new(),
            waiting_bots: VecDeque::new(),
            honor_env_overrides,
            recovery_epoch: 0,
            last_wake_epoch: 0,
        }
    }

    fn recompute(
        &mut self,
        now: Instant,
        probe: &dyn SystemProbe,
        cfg: &GovernorConfig,
        force_probe: bool,
        force_immediate_drop: bool,
    ) {
        let was_initialized = self.initialized;
        let prev_pressure = self.pressure;
        let prev_backpressure = self.backpressure;
        let should_probe = !self.initialized
            || force_probe
            || self.last_probe_at.is_none_or(|t| now.saturating_duration_since(t) >= cfg.probe_ttl);
        if should_probe {
            self.snapshot = probe.sample();
            self.last_probe_at = Some(now);
            self.pressure = classify_pressure(&self.snapshot);
        }

        let base_cap = hardware_cap(&self.snapshot);
        let env_cap = if self.honor_env_overrides { read_env_cap(ENV_GLOBAL_MAX) } else { None };
        let hw_cap = env_cap.map_or(base_cap, |cap| base_cap.min(cap)).clamp(MIN_CONCURRENCY, MAX_CONCURRENCY);
        self.hardware_cap = hw_cap;
        self.env_override = env_cap;

        if !self.initialized {
            self.current_budget = target_for_pressure(hw_cap, self.pressure).clamp(MIN_CONCURRENCY, hw_cap);
            self.initialized = true;
        }

        while let Some(front) = self.backpressure_events.front() {
            if now.saturating_duration_since(front.at) > cfg.backpressure_window {
                self.backpressure_events.pop_front();
            } else {
                break;
            }
        }

        let in_bp_cooldown =
            self.last_backpressure_at.is_some_and(|t| now.saturating_duration_since(t) < cfg.backpressure_cooldown);
        let usage_count = self.backpressure_events.iter().filter(|e| e.kind == BackpressureKind::UsageLimit).count();
        let rate_count = self.backpressure_events.iter().filter(|e| e.kind == BackpressureKind::RateLimit).count();
        let total_events = self.backpressure_events.len();

        self.backpressure = if total_events == 0 {
            if in_bp_cooldown { BackpressureState::Mild } else { BackpressureState::None }
        } else if usage_count >= 2 || rate_count >= 4 || total_events >= 5 {
            BackpressureState::Severe
        } else if usage_count >= 1 || rate_count >= 2 || total_events >= 2 {
            BackpressureState::Moderate
        } else {
            BackpressureState::Mild
        };

        let pressure_target = target_for_pressure(hw_cap, self.pressure);
        let bp_target = target_for_backpressure(hw_cap, self.backpressure);
        let desired = pressure_target.min(bp_target).clamp(MIN_CONCURRENCY, hw_cap);
        self.target_budget = desired;

        let prev_budget = self.current_budget;
        self.current_budget = self.current_budget.clamp(MIN_CONCURRENCY, hw_cap);

        match desired.cmp(&self.current_budget) {
            std::cmp::Ordering::Less => {
                self.rise_stable_since = None;
                let since = *self.drop_pending_since.get_or_insert(now);
                let drop_ready = force_immediate_drop
                    || desired == MIN_CONCURRENCY
                    || cfg.drop_debounce.is_zero()
                    || now.saturating_duration_since(since) >= cfg.drop_debounce;
                if drop_ready {
                    self.current_budget = desired;
                    self.last_drop_at = Some(now);
                    self.drop_pending_since = None;
                }
            }
            std::cmp::Ordering::Greater => {
                self.drop_pending_since = None;
                let in_drop_cooldown =
                    self.last_drop_at.is_some_and(|t| now.saturating_duration_since(t) < cfg.recovery_cooldown);
                if in_drop_cooldown {
                    self.rise_stable_since = None;
                } else {
                    let stable_since = *self.rise_stable_since.get_or_insert(now);
                    let debounce_ok =
                        cfg.rise_debounce.is_zero() || now.saturating_duration_since(stable_since) >= cfg.rise_debounce;
                    let interval_ok =
                        self.last_rise_at.is_none_or(|t| now.saturating_duration_since(t) >= cfg.step_up_interval);
                    if debounce_ok && interval_ok {
                        self.current_budget = (self.current_budget + 1).min(desired);
                        self.last_rise_at = Some(now);
                    }
                }
            }
            std::cmp::Ordering::Equal => {
                self.drop_pending_since = None;
                self.rise_stable_since = None;
            }
        }

        if was_initialized
            && (self.current_budget > prev_budget
                || self.pressure < prev_pressure
                || self.backpressure < prev_backpressure)
        {
            self.recovery_epoch = self.recovery_epoch.wrapping_add(1);
            wake_eligible_waiters_locked(self);
        }
    }

    fn in_cooldown(&self, now: Instant, cfg: &GovernorConfig) -> bool {
        let drop_cool = self.last_drop_at.is_some_and(|t| now.saturating_duration_since(t) < cfg.recovery_cooldown);
        let bp_cool =
            self.last_backpressure_at.is_some_and(|t| now.saturating_duration_since(t) < cfg.backpressure_cooldown);
        drop_cool || bp_cool
    }

    fn is_folder_leased(&self, folder_key: Option<&Path>) -> bool {
        folder_key.is_some_and(|key| self.active_folders.contains_key(key))
    }

    fn can_admit(&self, priority: Priority, folder_key: Option<&Path>, my_waiter_id: Option<u64>) -> bool {
        if self.is_folder_leased(folder_key) {
            return false;
        }
        let higher_waiting = self.waiters.iter().any(|w| {
            Some(w.id) != my_waiter_id
                && w.priority < priority
                && w.folder_key.as_deref().is_none_or(|k| !self.active_folders.contains_key(k))
        });
        if higher_waiting {
            return false;
        }
        if priority == Priority::P0Foreground {
            return self.active_by_priority[Priority::P0Foreground.index()] == 0
                || self.active_total < self.current_budget.max(MIN_CONCURRENCY);
        }
        let cap = tier_cap(
            self.current_budget,
            self.pressure,
            self.backpressure,
            self.active_by_priority[Priority::P0Foreground.index()],
            priority,
        );
        cap > 0 && self.active_total < cap
    }

    fn status(&self, now: Instant, cfg: &GovernorConfig) -> ConcurrencyStatus {
        ConcurrencyStatus {
            hardware_cap: self.hardware_cap,
            auto_budget: self.current_budget,
            target_budget: self.target_budget,
            active_count: self.active_total,
            active_by_priority: PriorityCounts {
                p0: self.active_by_priority[0],
                p1: self.active_by_priority[1],
                p2: self.active_by_priority[2],
                p3: self.active_by_priority[3],
            },
            waiting_count: self.waiters.len(),
            active_folder_leases: self.active_folders.len(),
            pressure: self.pressure,
            backpressure: self.backpressure,
            backpressure_events: self.backpressure_events.len(),
            in_cooldown: self.in_cooldown(now, cfg),
            env_override: self.env_override,
        }
    }
}

fn target_for_backpressure(hardware_cap: usize, state: BackpressureState) -> usize {
    let cap = hardware_cap.clamp(MIN_CONCURRENCY, MAX_CONCURRENCY);
    match state {
        BackpressureState::None => cap,
        BackpressureState::Mild => ((cap * 2) / 3).max(1).min(cap.saturating_sub(1).max(1)),
        BackpressureState::Moderate => (cap / 2).max(1),
        BackpressureState::Severe => MIN_CONCURRENCY,
    }
}

fn tier_cap(
    budget: usize,
    pressure: PressureLevel,
    backpressure: BackpressureState,
    active_p0: usize,
    priority: Priority,
) -> usize {
    let budget = budget.max(MIN_CONCURRENCY);
    let severe = pressure >= PressureLevel::Critical || backpressure >= BackpressureState::Severe;
    let high = pressure >= PressureLevel::High || backpressure >= BackpressureState::Moderate;
    let elevated = pressure >= PressureLevel::Elevated || backpressure >= BackpressureState::Mild;
    match priority {
        Priority::P0Foreground => budget,
        Priority::P1Interactive => {
            if severe && active_p0 > 0 {
                0
            } else {
                budget
            }
        }
        Priority::P2CrossBot => {
            if severe {
                0
            } else if high {
                (budget / 2).max(usize::from(budget >= 2))
            } else if elevated {
                budget.saturating_sub(1).max(1)
            } else {
                budget
            }
        }
        Priority::P3Routine => {
            if severe || backpressure >= BackpressureState::Moderate {
                0
            } else if high || elevated {
                usize::from(active_p0 == 0)
            } else {
                budget.saturating_sub(1).max(1)
            }
        }
    }
}

fn wake_eligible_waiters_locked(state: &GovernorState) {
    for waiter in &state.waiters {
        if state.can_admit(waiter.priority, waiter.folder_key.as_deref(), Some(waiter.id)) {
            waiter.notify.notify_one();
        }
    }
}

struct GovernorInner {
    probe: Arc<dyn SystemProbe>,
    config: GovernorConfig,
    state: Mutex<GovernorState>,
}

/// Host-wide concurrency governor shared across group turns, work threads, requests, and routines.
#[derive(Clone)]
pub struct Governor {
    inner: Arc<GovernorInner>,
}

impl Default for Governor {
    fn default() -> Self {
        Self::new()
    }
}

impl Governor {
    pub fn new() -> Self {
        Self::with_probe(Arc::new(LiveSystemProbe), GovernorConfig::default())
    }

    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        let probe = Arc::new(super::probe::StaticSystemProbe(super::probe::deterministic_low_pressure_snapshot()));
        let config = GovernorConfig {
            honor_env_overrides: false,
            wait_recheck_interval: Duration::from_millis(50),
            ..GovernorConfig::default()
        };
        Self::with_probe(probe, config)
    }

    #[cfg(test)]
    pub(crate) fn set_honor_env_overrides(&self, honor: bool) {
        self.inner.state.locked().honor_env_overrides = honor;
    }

    pub fn with_probe(probe: Arc<dyn SystemProbe>, config: GovernorConfig) -> Self {
        let honor_env_overrides = config.honor_env_overrides;
        Self {
            inner: Arc::new(GovernorInner {
                probe,
                config,
                state: Mutex::new(GovernorState::new(honor_env_overrides)),
            }),
        }
    }

    #[cfg(test)]
    pub fn hardware_cap(&self) -> usize {
        let mut state = self.inner.state.locked();
        state.recompute(Instant::now(), &*self.inner.probe, &self.inner.config, false, false);
        state.hardware_cap
    }

    pub fn group_hardware_cap(&self) -> usize {
        let mut state = self.inner.state.locked();
        state.recompute(Instant::now(), &*self.inner.probe, &self.inner.config, false, false);
        let cap = state.hardware_cap;
        let group_cap = if state.honor_env_overrides { read_env_cap(ENV_GROUP_MAX) } else { None };
        group_cap.map_or(cap, |g| cap.min(g)).max(MIN_CONCURRENCY)
    }

    #[cfg(test)]
    pub fn current_budget_at(&self, now: Instant) -> usize {
        let mut state = self.inner.state.locked();
        state.recompute(now, &*self.inner.probe, &self.inner.config, false, false);
        state.current_budget
    }

    pub fn effective_group_limit(&self, configured: Option<u8>) -> usize {
        self.effective_group_limit_at(configured, Instant::now())
    }

    pub fn effective_group_limit_at(&self, configured: Option<u8>, now: Instant) -> usize {
        let mut state = self.inner.state.locked();
        state.recompute(now, &*self.inner.probe, &self.inner.config, false, false);
        let auto = state.current_budget;
        let group_cap = if state.honor_env_overrides { read_env_cap(ENV_GROUP_MAX) } else { None };
        let cap = group_cap.map_or(auto, |g| auto.min(g)).max(MIN_CONCURRENCY);
        match configured.and_then(|v| (v > 0).then_some(usize::from(v).clamp(MIN_CONCURRENCY, MAX_CONCURRENCY))) {
            Some(limit) => limit.min(cap).max(MIN_CONCURRENCY),
            None => cap,
        }
    }

    pub fn status(&self) -> ConcurrencyStatus {
        self.status_at(Instant::now())
    }

    pub fn status_at(&self, now: Instant) -> ConcurrencyStatus {
        let mut state = self.inner.state.locked();
        state.recompute(now, &*self.inner.probe, &self.inner.config, true, false);
        state.status(now, &self.inner.config)
    }

    pub fn record_backpressure(&self, kind: BackpressureKind, backend: &str) {
        self.record_backpressure_at(kind, backend, Instant::now());
    }

    pub fn record_backpressure_at(&self, kind: BackpressureKind, backend: &str, now: Instant) {
        let mut state = self.inner.state.locked();
        state.backpressure_events.push_back(BackpressureEvent { at: now, kind });
        state.last_backpressure_at = Some(now);
        state.recompute(now, &*self.inner.probe, &self.inner.config, false, true);
        tracing::info!(
            backend,
            kind = ?kind,
            backpressure = ?state.backpressure,
            budget = state.current_budget,
            target = state.target_budget,
            events = state.backpressure_events.len(),
            "concurrency governor recorded upstream backpressure"
        );
    }

    /// Checks whether `dispatch::plan` can admit another work thread of `priority` and `isolation`.
    pub fn can_dispatch_work(
        &self,
        priority: Priority,
        isolation: &WorkIsolation,
        configured_max_threads: Option<u8>,
        extra_planned: usize,
    ) -> bool {
        self.can_dispatch_work_at(priority, isolation, configured_max_threads, extra_planned, Instant::now())
    }

    pub fn can_dispatch_work_at(
        &self,
        priority: Priority,
        isolation: &WorkIsolation,
        configured_max_threads: Option<u8>,
        extra_planned: usize,
        now: Instant,
    ) -> bool {
        let folder_key = isolation.shared_folder_key();
        let mut state = self.inner.state.locked();
        state.recompute(now, &*self.inner.probe, &self.inner.config, false, false);
        if state.is_folder_leased(folder_key.as_deref()) {
            return false;
        }
        let active_p0 = state.active_by_priority[Priority::P0Foreground.index()];
        if priority == Priority::P0Foreground {
            return active_p0.saturating_add(extra_planned) == 0
                || state.active_total.saturating_add(extra_planned) < state.current_budget.max(MIN_CONCURRENCY);
        }
        let tier = tier_cap(state.current_budget, state.pressure, state.backpressure, active_p0, priority);
        if tier == 0 {
            return false;
        }
        let configured_limit = configured_max_threads.filter(|&v| v > 0);
        let under_pressure = state.pressure >= PressureLevel::High || state.backpressure >= BackpressureState::Moderate;
        if configured_limit.is_none() || under_pressure || state.env_override.is_some() {
            state.active_total.saturating_add(extra_planned) < tier
        } else {
            true
        }
    }

    pub fn try_acquire(&self, priority: Priority, isolation: &WorkIsolation) -> Option<GovernorPermit> {
        self.try_acquire_at(priority, isolation, Instant::now())
    }

    pub fn try_acquire_at(
        &self,
        priority: Priority,
        isolation: &WorkIsolation,
        now: Instant,
    ) -> Option<GovernorPermit> {
        let folder_key = isolation.shared_folder_key();
        let mut state = self.inner.state.locked();
        state.recompute(now, &*self.inner.probe, &self.inner.config, false, false);
        self.try_acquire_locked(&mut state, priority, folder_key, None)
    }

    pub async fn acquire(&self, priority: Priority, isolation: WorkIsolation) -> GovernorPermit {
        let folder_key = isolation.shared_folder_key();
        let (waiter_id, waiter_notify) = {
            let mut state = self.inner.state.locked();
            state.recompute(Instant::now(), &*self.inner.probe, &self.inner.config, false, false);
            if let Some(permit) = self.try_acquire_locked(&mut state, priority, folder_key.clone(), None) {
                return permit;
            }
            state.next_waiter_id = state.next_waiter_id.saturating_add(1);
            let waiter_id = state.next_waiter_id;
            let notify = Arc::new(Notify::new());
            state.waiters.push(WaiterEntry {
                id: waiter_id,
                priority,
                folder_key: folder_key.clone(),
                notify: Arc::clone(&notify),
            });
            state.waiters.sort_by_key(|w| (w.priority, w.id));
            (waiter_id, notify)
        };

        let mut guard = WaiterGuard { inner: Arc::clone(&self.inner), waiter_id, armed: true };
        loop {
            let _ = tokio::time::timeout(self.inner.config.wait_recheck_interval, waiter_notify.notified()).await;
            let mut state = self.inner.state.locked();
            state.recompute(Instant::now(), &*self.inner.probe, &self.inner.config, false, false);
            if let Some(permit) = self.try_acquire_locked(&mut state, priority, folder_key.clone(), Some(waiter_id)) {
                state.waiters.retain(|w| w.id != waiter_id);
                guard.armed = false;
                wake_eligible_waiters_locked(&state);
                return permit;
            }
        }
    }

    #[cfg(test)]
    pub fn note_waiting_bot(&self, bot_id: &str) {
        let mut state = self.inner.state.locked();
        if state.waiting_bots.is_empty() {
            state.last_wake_epoch = state.recovery_epoch;
        }
        if !state.waiting_bots.iter().any(|existing| existing == bot_id) {
            state.waiting_bots.push_back(bot_id.to_owned());
        }
    }

    /// Registers `bot_id` for wake-up only while `recovery_epoch` still equals `expected_epoch`.
    /// Returns `false` if capacity or cooldown recovery already advanced the epoch so the caller can retry now.
    pub fn note_waiting_bot_if_epoch(&self, bot_id: &str, expected_epoch: u64) -> bool {
        let mut state = self.inner.state.locked();
        if state.recovery_epoch != expected_epoch {
            return false;
        }
        if state.waiting_bots.is_empty() {
            state.last_wake_epoch = state.recovery_epoch;
        }
        if !state.waiting_bots.iter().any(|existing| existing == bot_id) {
            state.waiting_bots.push_back(bot_id.to_owned());
        }
        true
    }

    pub fn recovery_epoch(&self) -> u64 {
        self.inner.state.locked().recovery_epoch
    }

    pub fn take_waiting_bots(&self) -> Vec<String> {
        let mut state = self.inner.state.locked();
        state.last_wake_epoch = state.recovery_epoch;
        state.waiting_bots.drain(..).collect()
    }

    pub fn has_waiting_bots(&self) -> bool {
        !self.inner.state.locked().waiting_bots.is_empty()
    }

    pub fn poll_recovery_wake_bots(&self) -> Vec<String> {
        self.poll_recovery_wake_bots_at(Instant::now())
    }

    pub fn poll_recovery_wake_bots_at(&self, now: Instant) -> Vec<String> {
        let mut state = self.inner.state.locked();
        if state.waiting_bots.is_empty() {
            return Vec::new();
        }
        state.recompute(now, &*self.inner.probe, &self.inner.config, false, false);
        if state.recovery_epoch == state.last_wake_epoch {
            Vec::new()
        } else {
            state.last_wake_epoch = state.recovery_epoch;
            state.waiting_bots.drain(..).collect()
        }
    }

    fn try_acquire_locked(
        &self,
        state: &mut GovernorState,
        priority: Priority,
        folder_key: Option<PathBuf>,
        my_waiter_id: Option<u64>,
    ) -> Option<GovernorPermit> {
        if !state.can_admit(priority, folder_key.as_deref(), my_waiter_id) {
            return None;
        }
        state.active_total = state.active_total.saturating_add(1);
        let idx = priority.index();
        state.active_by_priority[idx] = state.active_by_priority[idx].saturating_add(1);
        state.next_lease_id = state.next_lease_id.saturating_add(1);
        let lease_id = state.next_lease_id;
        if let Some(key) = &folder_key {
            state.active_folders.insert(key.clone(), lease_id);
        }
        Some(GovernorPermit { inner: Arc::clone(&self.inner), priority, folder_key, lease_id })
    }
}

struct WaiterGuard {
    inner: Arc<GovernorInner>,
    waiter_id: u64,
    armed: bool,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self.inner.state.locked();
            state.waiters.retain(|w| w.id != self.waiter_id);
            wake_eligible_waiters_locked(&state);
        }
    }
}

/// RAII slot and optional directory lease held across an active turn or group member flight.
pub struct GovernorPermit {
    inner: Arc<GovernorInner>,
    priority: Priority,
    folder_key: Option<PathBuf>,
    lease_id: u64,
}

impl std::fmt::Debug for GovernorPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GovernorPermit")
            .field("priority", &self.priority)
            .field("folder_key", &self.folder_key)
            .field("lease_id", &self.lease_id)
            .finish_non_exhaustive()
    }
}

impl Drop for GovernorPermit {
    fn drop(&mut self) {
        let mut state = self.inner.state.locked();
        state.active_total = state.active_total.saturating_sub(1);
        let idx = self.priority.index();
        state.active_by_priority[idx] = state.active_by_priority[idx].saturating_sub(1);
        if let Some(key) = &self.folder_key
            && state.active_folders.get(key) == Some(&self.lease_id)
        {
            state.active_folders.remove(key);
        }
        state.recovery_epoch = state.recovery_epoch.wrapping_add(1);
        wake_eligible_waiters_locked(&state);
    }
}
