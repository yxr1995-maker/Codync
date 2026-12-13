//! Physical-environment concurrency guardrails for group room turns.
//!
//! Live host probing delegates to [`crate::concurrency`], while offline [`HostResources`] fixtures
//! remain available for unit tests.

use crate::concurrency::probe::{LiveSystemProbe, SystemProbe};
#[cfg(test)]
use crate::concurrency::{ENV_GLOBAL_MAX, ENV_GROUP_MAX, GIB};
use crate::concurrency::{PressureLevel, classify_pressure};
#[cfg(test)]
use std::num::NonZero;

pub(super) const MIN_CONCURRENCY: usize = crate::concurrency::MIN_CONCURRENCY;
pub(super) const MAX_CONCURRENCY: usize = crate::concurrency::MAX_CONCURRENCY;
#[expect(dead_code, reason = "documented default for future UI display")]
pub(super) const DEFAULT_CONCURRENCY: usize = 4;
pub(super) const MEMORY_SAFE_FLOOR_BYTES: u64 = crate::concurrency::MEMORY_SAFE_FLOOR_BYTES;
#[expect(dead_code, reason = "published memory budget constant used by the ratio check below")]
pub(super) const MEMORY_SAFE_RATIO: f64 = 0.15;
#[cfg(test)]
pub(super) const ENV_OVERRIDE: &str = ENV_GROUP_MAX;

pub(super) trait HostResources: Send + Sync {
    #[cfg(test)]
    fn logical_cpus(&self) -> usize;
    fn total_ram_bytes(&self) -> u64;
    fn available_ram_bytes(&self) -> u64;
    fn pressure_level(&self) -> Option<PressureLevel> {
        None
    }
}

pub(super) struct SystemResources;

impl HostResources for SystemResources {
    #[cfg(test)]
    fn logical_cpus(&self) -> usize {
        std::thread::available_parallelism().map_or(MIN_CONCURRENCY, NonZero::get)
    }

    fn total_ram_bytes(&self) -> u64 {
        LiveSystemProbe.sample().total_ram_bytes
    }

    fn available_ram_bytes(&self) -> u64 {
        LiveSystemProbe.sample().available_ram_bytes.unwrap_or(0)
    }

    fn pressure_level(&self) -> Option<PressureLevel> {
        Some(classify_pressure(&LiveSystemProbe.sample()))
    }
}

/// Reads one kB-valued field from `/proc/meminfo` (offline fixtures live in the unit tests).
#[cfg(test)]
pub(super) fn parse_meminfo_kb(text: &str, field: &str) -> Option<u64> {
    crate::concurrency::probe::parse_meminfo_kb(text, field)
}

#[cfg(test)]
pub(super) fn clamp(value: usize) -> usize {
    value.clamp(MIN_CONCURRENCY, MAX_CONCURRENCY)
}

#[cfg(test)]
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

/// Static cap: CPU count balanced against a conservative RAM budget, with optional env overrides.
#[cfg(test)]
pub(super) fn host_concurrency_cap(resources: &dyn HostResources) -> usize {
    let cpus = resources.logical_cpus().max(MIN_CONCURRENCY);
    let ram_gib = resources.total_ram_bytes() / GIB;
    let ram_budget = (ram_gib / 3).max(MIN_CONCURRENCY as u64).min(usize::MAX as u64) as usize;
    let mut cap = clamp(cpus.min(ram_budget));
    for var in [ENV_GLOBAL_MAX, ENV_OVERRIDE] {
        if let Some(value) = read_env_cap(var) {
            cap = cap.min(value);
        }
    }
    cap
}

/// Dynamic cap: severe memory pressure leaves one serial member; otherwise the hard ceiling.
pub(super) fn runtime_pressure_cap(resources: &dyn HostResources) -> usize {
    if let Some(level) = resources.pressure_level() {
        return if level >= PressureLevel::Critical { MIN_CONCURRENCY } else { MAX_CONCURRENCY };
    }
    let total = resources.total_ram_bytes();
    let threshold = total.saturating_mul(15) / 100;
    let threshold = threshold.max(MEMORY_SAFE_FLOOR_BYTES);
    if resources.available_ram_bytes() < threshold { MIN_CONCURRENCY } else { MAX_CONCURRENCY }
}

/// Effective limit for a room turn: configured value, hardware cap and dynamic pressure, never zero.
#[cfg(test)]
pub(super) fn effective_concurrency(
    _resources: &dyn HostResources,
    configured: Option<u8>,
    host_cap: usize,
    pressure_cap: usize,
) -> usize {
    let configured = configured.and_then(|value| if value == 0 { None } else { Some(clamp(value as usize)) });
    configured.unwrap_or(host_cap).min(host_cap).min(pressure_cap).max(MIN_CONCURRENCY)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub struct FakeResources {
        pub logical_cpus: usize,
        pub total_ram_bytes: u64,
        pub available_ram_bytes: u64,
    }

    impl HostResources for FakeResources {
        fn logical_cpus(&self) -> usize {
            self.logical_cpus
        }
        fn total_ram_bytes(&self) -> u64 {
            self.total_ram_bytes
        }
        fn available_ram_bytes(&self) -> u64 {
            self.available_ram_bytes
        }
    }

    #[test]
    fn parse_meminfo_fixtures() {
        let text = "MemTotal:       16384256 kB\nMemFree:          123456 kB\nMemAvailable:   10485760 kB\n";
        assert_eq!(parse_meminfo_kb(text, "MemTotal:"), Some(16_384_256));
        assert_eq!(parse_meminfo_kb(text, "MemAvailable:"), Some(10_485_760));
        assert_eq!(parse_meminfo_kb(text, "Missing:"), None);
    }
}
