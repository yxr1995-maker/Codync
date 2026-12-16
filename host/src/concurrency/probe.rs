//! Cross-platform system pressure and hardware capacity probes.
//!
//! All OS reads sit behind [`SystemProbe`] so the concurrency governor and its
//! unit tests can evaluate deterministic [`SystemSnapshot`] fixtures offline.

use serde::{Deserialize, Serialize};
use std::num::NonZero;

pub const MIN_CONCURRENCY: usize = 1;
pub const MAX_CONCURRENCY: usize = 16;
pub const MEMORY_SAFE_FLOOR_BYTES: u64 = 1_500 * 1024 * 1024;
pub const GIB: u64 = 1024 * 1024 * 1024;

/// Coarse system resource pressure classification derived from kernel signals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PressureLevel {
    #[default]
    Normal,
    Elevated,
    High,
    Critical,
}

/// Point-in-time hardware and pressure metrics collected from the host OS.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemSnapshot {
    pub logical_cpus: usize,
    pub total_ram_bytes: u64,
    /// Linux `MemAvailable` in bytes; intentionally `None` on macOS where `vm_stat` conflates
    /// reclaimable file cache with real memory pressure.
    pub available_ram_bytes: Option<u64>,
    /// macOS kernel `kern.memorystatus_vm_pressure_level` (`1` normal, `2` warn, `4` critical).
    pub macos_vm_pressure_level: Option<u32>,
    pub swap_used_bytes: Option<u64>,
    pub swap_total_bytes: Option<u64>,
    pub load_avg_1m: Option<f64>,
    pub psi_memory_some_avg10: Option<f64>,
    pub psi_memory_full_avg10: Option<f64>,
    pub psi_cpu_some_avg10: Option<f64>,
}

/// Abstraction over OS resource probing for deterministic unit tests.
pub trait SystemProbe: Send + Sync {
    fn sample(&self) -> SystemSnapshot;
}

/// Live OS probe backed by macOS kernel sysctls and Linux `/proc`.
#[derive(Default, Debug)]
pub struct LiveSystemProbe;

impl SystemProbe for LiveSystemProbe {
    fn sample(&self) -> SystemSnapshot {
        sample_live()
    }
}

/// Deterministic low-pressure probe used by `Hub` test fixtures so host loadavg spikes never fail tests.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct StaticSystemProbe(pub SystemSnapshot);

#[cfg(test)]
impl SystemProbe for StaticSystemProbe {
    fn sample(&self) -> SystemSnapshot {
        self.0.clone()
    }
}

#[cfg(test)]
pub(crate) fn deterministic_low_pressure_snapshot() -> SystemSnapshot {
    SystemSnapshot { logical_cpus: 8, total_ram_bytes: 32 * GIB, ..SystemSnapshot::default() }
}

fn logical_cpus() -> usize {
    std::thread::available_parallelism().map_or(MIN_CONCURRENCY, NonZero::get)
}

#[cfg(target_os = "macos")]
fn sample_live() -> SystemSnapshot {
    let cpus = logical_cpus();
    let total_ram_bytes =
        sysctl_u64(c"hw.memsize").unwrap_or_else(|| (cpus.saturating_mul(2) as u64).saturating_mul(GIB));
    let macos_vm_pressure_level =
        sysctl_i32(c"kern.memorystatus_vm_pressure_level").and_then(|level| u32::try_from(level).ok());
    let (swap_used_bytes, swap_total_bytes) = match sysctl_swapusage() {
        Some((used, total)) => (Some(used), Some(total)),
        None => (None, None),
    };
    SystemSnapshot {
        logical_cpus: cpus,
        total_ram_bytes,
        available_ram_bytes: None,
        macos_vm_pressure_level,
        swap_used_bytes,
        swap_total_bytes,
        load_avg_1m: unix_load_avg_1m(),
        psi_memory_some_avg10: None,
        psi_memory_full_avg10: None,
        psi_cpu_some_avg10: None,
    }
}

#[cfg(target_os = "linux")]
fn sample_live() -> SystemSnapshot {
    let cpus = logical_cpus();
    let meminfo = std::fs::read_to_string("/proc/meminfo").map(|s| parse_meminfo(&s)).unwrap_or_default();
    let total_ram_bytes = meminfo.total.unwrap_or_else(|| (cpus.saturating_mul(2) as u64).saturating_mul(GIB));
    let mem_psi = std::fs::read_to_string("/proc/pressure/memory").ok().map(|s| parse_psi(&s));
    let cpu_psi = std::fs::read_to_string("/proc/pressure/cpu").ok().map(|s| parse_psi(&s));
    let load_avg_1m =
        std::fs::read_to_string("/proc/loadavg").ok().and_then(|s| parse_proc_loadavg(&s)).or_else(unix_load_avg_1m);
    SystemSnapshot {
        logical_cpus: cpus,
        total_ram_bytes,
        available_ram_bytes: meminfo.available,
        macos_vm_pressure_level: None,
        swap_used_bytes: meminfo.swap_used,
        swap_total_bytes: meminfo.swap_total,
        load_avg_1m,
        psi_memory_some_avg10: mem_psi.and_then(|p| p.some_avg10),
        psi_memory_full_avg10: mem_psi.and_then(|p| p.full_avg10),
        psi_cpu_some_avg10: cpu_psi.and_then(|p| p.some_avg10),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sample_live() -> SystemSnapshot {
    let cpus = logical_cpus();
    SystemSnapshot {
        logical_cpus: cpus,
        total_ram_bytes: (cpus.saturating_mul(2) as u64).saturating_mul(GIB),
        ..SystemSnapshot::default()
    }
}

#[cfg(unix)]
fn unix_load_avg_1m() -> Option<f64> {
    let mut avg = [0.0_f64; 1];
    // SAFETY: `avg` has space for 1 `f64` element, matching `nelem = 1`.
    let count = unsafe { libc::getloadavg(avg.as_mut_ptr(), 1) };
    (count >= 1 && avg[0].is_finite() && avg[0] >= 0.0).then_some(avg[0])
}

#[cfg(target_os = "macos")]
fn sysctl_u64(name: &std::ffi::CStr) -> Option<u64> {
    let mut value: u64 = 0;
    let mut len = size_of::<u64>();
    // SAFETY: `name` is NUL-terminated and `value` has `len` writable bytes.
    let rc =
        unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut value).cast(), &raw mut len, std::ptr::null_mut(), 0) };
    (rc == 0 && len == size_of::<u64>()).then_some(value)
}

#[cfg(target_os = "macos")]
fn sysctl_i32(name: &std::ffi::CStr) -> Option<i32> {
    let mut value: i32 = 0;
    let mut len = size_of::<i32>();
    // SAFETY: `name` is NUL-terminated and `value` has `len` writable bytes.
    let rc =
        unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut value).cast(), &raw mut len, std::ptr::null_mut(), 0) };
    (rc == 0 && len == size_of::<i32>()).then_some(value)
}

#[cfg(target_os = "macos")]
fn sysctl_swapusage() -> Option<(u64, u64)> {
    // Mirrors macOS C `struct xsw_usage`.
    #[repr(C)]
    struct XswUsage {
        total: u64,
        avail: u64,
        used: u64,
        pagesize: u32,
        encrypted: i32,
    }
    let mut usage = std::mem::MaybeUninit::<XswUsage>::uninit();
    let mut len = size_of::<XswUsage>();
    // SAFETY: `c"vm.swapusage"` is NUL-terminated and `usage` holds `len` writable bytes for `xsw_usage`.
    let rc = unsafe {
        libc::sysctlbyname(c"vm.swapusage".as_ptr(), usage.as_mut_ptr().cast(), &raw mut len, std::ptr::null_mut(), 0)
    };
    if rc != 0 || len != size_of::<XswUsage>() {
        return None;
    }
    // SAFETY: `sysctlbyname` succeeded and wrote all bytes of `XswUsage`.
    let usage = unsafe { usage.assume_init() };
    Some((usage.used, usage.total))
}

/// Parsed byte fields from Linux `/proc/meminfo`.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MeminfoSample {
    pub total: Option<u64>,
    pub available: Option<u64>,
    pub swap_total: Option<u64>,
    pub swap_used: Option<u64>,
}

/// Parses a single kB-valued entry from `/proc/meminfo`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_meminfo_kb(text: &str, field: &str) -> Option<u64> {
    text.lines().find_map(|line| line.strip_prefix(field)?.split_whitespace().next()?.parse::<u64>().ok())
}

/// Parses memory and swap totals from `/proc/meminfo`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_meminfo(text: &str) -> MeminfoSample {
    let total = parse_meminfo_kb(text, "MemTotal:").map(|kb| kb.saturating_mul(1024));
    let available = parse_meminfo_kb(text, "MemAvailable:").map(|kb| kb.saturating_mul(1024));
    let swap_total = parse_meminfo_kb(text, "SwapTotal:").map(|kb| kb.saturating_mul(1024));
    let swap_free = parse_meminfo_kb(text, "SwapFree:").map(|kb| kb.saturating_mul(1024));
    let swap_used = match (swap_total, swap_free) {
        (Some(total), Some(free)) => Some(total.saturating_sub(free)),
        _ => None,
    };
    MeminfoSample { total, available, swap_total, swap_used }
}

/// Parsed `avg10` fields from Linux `/proc/pressure/{memory,cpu}`.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PsiSample {
    pub some_avg10: Option<f64>,
    pub full_avg10: Option<f64>,
}

/// Parses a PSI proc file (`some avg10=...` and optional `full avg10=...`).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_psi(text: &str) -> PsiSample {
    let mut sample = PsiSample::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(kind) = parts.next() else { continue };
        let avg10 = parts
            .find_map(|token| token.strip_prefix("avg10="))
            .and_then(|raw| raw.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0);
        match kind {
            "some" => sample.some_avg10 = avg10,
            "full" => sample.full_avg10 = avg10,
            _ => {}
        }
    }
    sample
}

/// Parses the 1-minute load average from Linux `/proc/loadavg`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_loadavg(text: &str) -> Option<f64> {
    text.split_whitespace().next()?.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

/// Computes the static hardware concurrency cap from CPU count and RAM, clamped to `1..=16`.
pub fn hardware_cap(snapshot: &SystemSnapshot) -> usize {
    let cpus = snapshot.logical_cpus.max(MIN_CONCURRENCY);
    let ram_gib = snapshot.total_ram_bytes / GIB;
    let ram_budget = usize::try_from((ram_gib / 3).max(MIN_CONCURRENCY as u64)).unwrap_or(MAX_CONCURRENCY);
    cpus.min(ram_budget).clamp(MIN_CONCURRENCY, MAX_CONCURRENCY)
}

/// Evaluates system pressure across kernel memory pressure, `MemAvailable`, swap, PSI, and CPU load.
pub fn classify_pressure(snapshot: &SystemSnapshot) -> PressureLevel {
    let mut level = PressureLevel::Normal;

    // macOS kernel memory pressure level (1 = normal, 2 = warn, 4 = critical).
    if let Some(vm) = snapshot.macos_vm_pressure_level {
        let vm_level = match vm {
            4.. => PressureLevel::Critical,
            2 | 3 => PressureLevel::High,
            0 | 1 => PressureLevel::Normal,
        };
        level = level.max(vm_level);
    }

    // Linux MemAvailable check (skipped when macOS pressure level is present).
    if snapshot.macos_vm_pressure_level.is_none()
        && let Some(avail) = snapshot.available_ram_bytes
        && snapshot.total_ram_bytes > 0
    {
        let ratio = avail as f64 / snapshot.total_ram_bytes as f64;
        let mem_level = if avail < MEMORY_SAFE_FLOOR_BYTES || ratio < 0.08 {
            PressureLevel::Critical
        } else if ratio < 0.15 {
            PressureLevel::High
        } else if ratio < 0.25 {
            PressureLevel::Elevated
        } else {
            PressureLevel::Normal
        };
        level = level.max(mem_level);
    }

    // Swap thrashing check.
    if let Some(used) = snapshot.swap_used_bytes
        && used > 0
    {
        let swap_total = snapshot.swap_total_bytes.unwrap_or(0);
        let swap_ratio = if swap_total > 0 { used as f64 / swap_total as f64 } else { 0.0 };
        let ram_ratio = if snapshot.total_ram_bytes > 0 { used as f64 / snapshot.total_ram_bytes as f64 } else { 0.0 };
        let swap_level = if (swap_total > 0 && swap_ratio >= 0.95 && used >= 8 * GIB)
            || (snapshot.total_ram_bytes > 0 && ram_ratio >= 0.75 && used >= 4 * GIB)
        {
            PressureLevel::Critical
        } else if (swap_total > 0 && swap_ratio >= 0.85 && used >= 2 * GIB)
            || (snapshot.total_ram_bytes > 0 && ram_ratio >= 0.50 && used >= 2 * GIB)
            || (snapshot.total_ram_bytes == 0 && used >= 8 * GIB)
        {
            PressureLevel::High
        } else if (snapshot.total_ram_bytes > 0 && ram_ratio >= 0.25 && used >= GIB)
            || (snapshot.total_ram_bytes == 0 && used >= 4 * GIB)
        {
            PressureLevel::Elevated
        } else {
            PressureLevel::Normal
        };
        level = level.max(swap_level);
    }

    // Linux PSI memory pressure.
    let mem_full = snapshot.psi_memory_full_avg10.unwrap_or(0.0);
    let mem_some = snapshot.psi_memory_some_avg10.unwrap_or(0.0);
    if mem_full >= 15.0 || mem_some >= 40.0 {
        level = level.max(PressureLevel::Critical);
    } else if mem_full >= 5.0 || mem_some >= 20.0 {
        level = level.max(PressureLevel::High);
    } else if mem_some >= 8.0 {
        level = level.max(PressureLevel::Elevated);
    }

    // Linux PSI CPU pressure.
    if let Some(cpu_some) = snapshot.psi_cpu_some_avg10 {
        if cpu_some >= 60.0 {
            level = level.max(PressureLevel::High);
        } else if cpu_some >= 25.0 {
            level = level.max(PressureLevel::Elevated);
        }
    }

    // CPU loadavg normalized per logical CPU.
    if let Some(load) = snapshot.load_avg_1m {
        let cpus = snapshot.logical_cpus.max(MIN_CONCURRENCY) as f64;
        let per_cpu = load / cpus;
        let load_level = if per_cpu >= 8.0 {
            PressureLevel::Critical
        } else if per_cpu >= 4.0 {
            PressureLevel::High
        } else if per_cpu >= 2.0 {
            PressureLevel::Elevated
        } else {
            PressureLevel::Normal
        };
        level = level.max(load_level);
    }

    level
}

/// Maps hardware cap and current [`PressureLevel`] to a target slot budget.
pub fn target_for_pressure(hardware_cap: usize, level: PressureLevel) -> usize {
    let cap = hardware_cap.clamp(MIN_CONCURRENCY, MAX_CONCURRENCY);
    match level {
        PressureLevel::Normal => cap,
        PressureLevel::Elevated => ((cap * 3) / 4).max(1).min(cap.saturating_sub(1).max(1)),
        PressureLevel::High => (cap / 2).max(1),
        PressureLevel::Critical => MIN_CONCURRENCY,
    }
}
