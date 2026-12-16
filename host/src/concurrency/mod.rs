//! Host-wide global auto-concurrency governor.
//!
//! Replaces per-bot/per-group manual concurrency knobs with hardware-aware adaptive capacity,
//! upstream rate/usage limit backpressure, 4-tier priority scheduling, and same-folder
//! serialization for unisolated workspace writes.

mod folder_guard;
mod governor;
pub mod probe;
#[cfg(test)]
mod tests;

pub use folder_guard::{WorkIsolation, canonicalize_folder};
pub use governor::{BackpressureKind, ConcurrencyStatus, Governor, GovernorPermit, Priority};
#[cfg(test)]
pub use governor::{ENV_GLOBAL_MAX, ENV_GROUP_MAX, GovernorConfig, parse_env_cap_str};
#[cfg(test)]
pub use probe::GIB;
pub use probe::MAX_CONCURRENCY;
#[cfg(test)]
pub use probe::{MIN_CONCURRENCY, PressureLevel, classify_pressure};

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// RAII environment variable guard tied to an active `TEST_ENV_LOCK` guard so even panicking tests
/// cannot leak process-wide env mutations to parallel tests.
#[cfg(test)]
pub(crate) struct EnvGuard<'a> {
    _lock: &'a std::sync::MutexGuard<'a, ()>,
    key: &'static str,
    prev: Option<String>,
}

#[cfg(test)]
impl<'a> EnvGuard<'a> {
    pub(crate) fn set(lock: &'a std::sync::MutexGuard<'a, ()>, key: &'static str, val: Option<&str>) -> Self {
        let prev = std::env::var(key).ok();
        match val {
            // SAFETY: callers hold `TEST_ENV_LOCK` for the entire lifetime `'a` of this guard.
            Some(v) => unsafe { std::env::set_var(key, v) },
            // SAFETY: callers hold `TEST_ENV_LOCK` for the entire lifetime `'a` of this guard.
            None => unsafe { std::env::remove_var(key) },
        }
        Self { _lock: lock, key, prev }
    }
}

#[cfg(test)]
impl Drop for EnvGuard<'_> {
    fn drop(&mut self) {
        match &self.prev {
            // SAFETY: `_lock` outlives `self`, so `TEST_ENV_LOCK` remains held across restoration.
            Some(v) => unsafe { std::env::set_var(self.key, v) },
            // SAFETY: `_lock` outlives `self`, so `TEST_ENV_LOCK` remains held across restoration.
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}
