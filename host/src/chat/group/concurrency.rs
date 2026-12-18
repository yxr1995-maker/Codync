//! Group-room concurrency helpers with automatic hardware/pressure clamping disabled.

use crate::concurrency::{ENV_GLOBAL_MAX, ENV_GROUP_MAX};

pub(super) const MIN_CONCURRENCY: usize = crate::concurrency::MIN_CONCURRENCY;
pub(super) const MAX_CONCURRENCY: usize = crate::concurrency::MAX_CONCURRENCY;
#[expect(dead_code, reason = "documented default for future UI display")]
pub(super) const DEFAULT_CONCURRENCY: usize = 4;
pub(super) const ENV_OVERRIDE: &str = ENV_GROUP_MAX;

pub(super) trait HostResources: Send + Sync {}

/// Reads one kB-valued field from `/proc/meminfo` (offline fixtures live in the unit tests).
pub(super) fn parse_meminfo_kb(text: &str, field: &str) -> Option<u64> {
    crate::concurrency::probe::parse_meminfo_kb(text, field)
}

pub(super) fn clamp(value: usize) -> usize {
    value.clamp(MIN_CONCURRENCY, MAX_CONCURRENCY)
}

fn read_env_cap(var: &str) -> Option<usize> {
    let raw = std::env::var(var).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = crate::concurrency::parse_env_cap_str(trimmed);
    if parsed.is_none() {
        tracing::warn!(variable = var, "invalid concurrency override ignored");
    }
    parsed
}

/// Default cap is `MAX_CONCURRENCY` (16), clamped only by explicit env overrides.
pub(super) fn host_concurrency_cap(_resources: &dyn HostResources) -> usize {
    let mut cap = MAX_CONCURRENCY;
    for var in [ENV_GLOBAL_MAX, ENV_OVERRIDE] {
        if let Some(value) = read_env_cap(var) {
            cap = cap.min(value);
        }
    }
    cap
}

/// Automatic runtime pressure throttling is disabled; always returns `MAX_CONCURRENCY` (16).
pub(super) fn runtime_pressure_cap(_resources: &dyn HostResources) -> usize {
    MAX_CONCURRENCY
}

/// Effective limit for a room turn: configured value, env cap, or `MAX_CONCURRENCY` (16), never zero.
pub(super) fn effective_concurrency(
    _resources: &dyn HostResources,
    configured: Option<u8>,
    host_cap: usize,
    pressure_cap: usize,
) -> usize {
    let configured = configured.and_then(|value| if value == 0 { None } else { Some(clamp(value as usize)) });
    configured.unwrap_or(host_cap).min(host_cap).min(pressure_cap).max(MIN_CONCURRENCY)
}

pub(super) mod tests {
    use super::*;

    pub struct FakeResources;

    impl HostResources for FakeResources {}

    #[test]
    fn parse_meminfo_fixtures() {
        let text = "MemTotal:       16384256 kB\nMemFree:          123456 kB\nMemAvailable:   10485760 kB\n";
        assert_eq!(parse_meminfo_kb(text, "MemTotal:"), Some(16_384_256));
        assert_eq!(parse_meminfo_kb(text, "MemAvailable:"), Some(10_485_760));
        assert_eq!(parse_meminfo_kb(text, "Missing:"), None);
    }
}
