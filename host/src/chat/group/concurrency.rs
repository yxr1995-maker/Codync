//! Physical-environment concurrency guardrails for group room turns.
//!
//! The static cap follows the computer's CPU count and RAM, with a hard ceiling. A second, dynamic
//! cap watches available memory and demotes new work to a single in-flight member when the machine
//! is under pressure. All OS probes live behind [`HostResources`] so the rules are testable offline.

use std::env;
use std::fs;
use std::num::NonZero;

pub(super) const MIN_CONCURRENCY: usize = 1;
pub(super) const MAX_CONCURRENCY: usize = 16;
#[expect(dead_code, reason = "documented default for future UI display")]
pub(super) const DEFAULT_CONCURRENCY: usize = 4;
pub(super) const MEMORY_SAFE_FLOOR_BYTES: u64 = 1_500 * 1024 * 1024;
#[expect(dead_code, reason = "published memory budget constant used by the ratio check below")]
pub(super) const MEMORY_SAFE_RATIO: f64 = 0.15;
pub(super) const ENV_OVERRIDE: &str = "CODYNC_MAX_GROUP_CONCURRENCY";

const GIB: u64 = 1024 * 1024 * 1024;

pub(super) trait HostResources: Send + Sync {
    fn logical_cpus(&self) -> usize;
    fn total_ram_bytes(&self) -> u64;
    fn available_ram_bytes(&self) -> u64;
}

pub(super) struct SystemResources;

impl HostResources for SystemResources {
    fn logical_cpus(&self) -> usize {
        std::thread::available_parallelism().map_or(MIN_CONCURRENCY, NonZero::get)
    }

    fn total_ram_bytes(&self) -> u64 {
        #[cfg(target_os = "linux")]
        if let Ok(text) = fs::read_to_string("/proc/meminfo")
            && let Some(kb) = parse_meminfo_kb(&text, "MemTotal:")
        {
            return kb.saturating_mul(1024);
        }
        #[cfg(target_os = "macos")]
        if let Ok(text) = crate::chat::group::concurrency::command_output("sysctl", &["hw.memsize"])
            && let Some(bytes) = text.trim().parse::<u64>().ok()
        {
            return bytes;
        }
        self.logical_cpus().saturating_mul(2) as u64 * GIB
    }

    fn available_ram_bytes(&self) -> u64 {
        #[cfg(target_os = "linux")]
        if let Ok(text) = fs::read_to_string("/proc/meminfo")
            && let Some(kb) = parse_meminfo_kb(&text, "MemAvailable:")
        {
            return kb.saturating_mul(1024);
        }
        #[cfg(target_os = "macos")]
        if let Ok(text) = crate::chat::group::concurrency::command_output("vm_stat", &[])
            && let Some(bytes) = parse_vm_stat_pages(&text)
        {
            return bytes;
        }
        0
    }
}

#[cfg(target_os = "macos")]
pub(super) fn command_output(program: &str, args: &[&str]) -> std::io::Result<String> {
    let output = std::process::Command::new(program).args(args).output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!("{program} failed")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Reads one kB-valued field from `/proc/meminfo` (offline fixtures live in the unit tests).
pub(super) fn parse_meminfo_kb(text: &str, field: &str) -> Option<u64> {
    text.lines().find_map(|line| line.strip_prefix(field).and_then(|v| v.split_whitespace().next())?.parse().ok())
}

/// `vm_stat` reports page counts plus the byte size of one page.
#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_vm_stat_pages(text: &str) -> Option<u64> {
    let page_size = text.lines().find_map(|line| {
        let value = line.split("page size of").nth(1)?;
        value.split_whitespace().next()?.parse::<u64>().ok()
    })?;
    let free = parse_vm_stat_field(text, "Pages free:")?;
    let inactive = parse_vm_stat_field(text, "Pages inactive:")?;
    free.saturating_add(inactive).checked_mul(page_size)
}

#[cfg(any(target_os = "macos", test))]
fn parse_vm_stat_field(text: &str, field: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix(field)?.trim_end_matches('.').trim().replace(',', "").parse().ok())
}

pub(super) fn clamp(value: usize) -> usize {
    value.clamp(MIN_CONCURRENCY, MAX_CONCURRENCY)
}

/// Static cap: CPU count balanced against a conservative RAM budget, with an optional local override.
pub(super) fn host_concurrency_cap(resources: &dyn HostResources) -> usize {
    let cpus = resources.logical_cpus().max(MIN_CONCURRENCY);
    let ram_gib = resources.total_ram_bytes() / GIB;
    let ram_budget = (ram_gib / 3).max(MIN_CONCURRENCY as u64).min(usize::MAX as u64) as usize;
    let mut cap = clamp(cpus.min(ram_budget));
    if let Some(value) = env::var(ENV_OVERRIDE).ok().and_then(|raw| {
        let n = raw.trim().parse::<usize>().ok()?;
        (n > 0).then_some(clamp(n))
    }) {
        cap = cap.min(value);
    } else if env::var(ENV_OVERRIDE).is_ok_and(|raw| !raw.trim().is_empty()) {
        tracing::warn!(variable = ENV_OVERRIDE, "invalid concurrency override ignored");
    }
    cap
}

/// Dynamic cap: severe memory pressure leaves one serial member; otherwise the hard ceiling.
pub(super) fn runtime_pressure_cap(resources: &dyn HostResources) -> usize {
    let total = resources.total_ram_bytes();
    let threshold = total.saturating_mul(15) / 100;
    let threshold = threshold.max(MEMORY_SAFE_FLOOR_BYTES);
    if resources.available_ram_bytes() < threshold { MIN_CONCURRENCY } else { MAX_CONCURRENCY }
}

/// Effective limit for a room turn: configured value, hardware cap and dynamic pressure, never zero.
pub(super) fn effective_concurrency(
    _resources: &dyn HostResources,
    configured: Option<u8>,
    host_cap: usize,
    pressure_cap: usize,
) -> usize {
    let configured = configured.and_then(|value| if value == 0 { None } else { Some(clamp(value as usize)) });
    configured.unwrap_or(host_cap).min(host_cap).min(pressure_cap).max(MIN_CONCURRENCY)
}

pub(super) fn system_host_cap() -> usize {
    host_concurrency_cap(&SystemResources)
}

pub(super) fn system_effective_concurrency(configured: Option<u8>) -> usize {
    let resources = SystemResources;
    let host_cap = host_concurrency_cap(&resources);
    let pressure_cap = runtime_pressure_cap(&resources);
    effective_concurrency(&resources, configured, host_cap, pressure_cap)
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

    #[test]
    fn parse_vm_stat_fixture() {
        let text = "Mach Virtual Memory Statistics:\nPages free: 100.\nPages inactive: 25.\npage size of 16384 bytes\n";
        assert_eq!(parse_vm_stat_pages(text), Some(2_048_000));
    }
}
