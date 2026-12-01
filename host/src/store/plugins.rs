//! Durable plugin state in SQLite KV: enabled flags, crash counts, and monotonic `plugins_rev`.

use super::Store;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const KEY: &str = "plugins_v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginKvRecord {
    pub enabled: bool,
    pub crash_count: u32,
}

impl Default for PluginKvRecord {
    fn default() -> Self {
        Self { enabled: true, crash_count: 0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginsKvState {
    pub plugins: BTreeMap<String, PluginKvRecord>,
    pub plugins_rev: u64,
}

impl Store {
    /// Reads the durable plugin state (or default empty state when none was ever written).
    pub fn plugins_state(&self) -> Result<PluginsKvState> {
        self.kv_read(KEY)?.map_or_else(|| Ok(PluginsKvState::default()), |v| Ok(serde_json::from_str(&v)?))
    }

    /// Atomically mutates durable plugin state, bumping global `rev` and `plugins_rev` monotonically.
    pub fn update_plugins_state(
        &self,
        mutate: impl FnOnce(&mut PluginsKvState) -> bool,
    ) -> Result<(PluginsKvState, bool)> {
        let mut current = self.plugins_state()?;
        if !mutate(&mut current) {
            return Ok((current, false));
        }
        self.kv_set_stamped(KEY, |revision| {
            let rev = u64::try_from(revision).unwrap_or(0);
            current.plugins_rev = rev.max(current.plugins_rev.saturating_add(1));
            Ok(serde_json::to_string(&current)?)
        })?;
        Ok((current, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugins_state_persists_and_bumps_rev_monotonically() {
        let store = crate::store::tests::temp_store();
        let initial = store.plugins_state().unwrap();
        assert_eq!(initial.plugins_rev, 0);
        assert!(initial.plugins.is_empty());

        let (s1, changed) = store
            .update_plugins_state(|s| {
                s.plugins.insert("alpha".into(), PluginKvRecord { enabled: true, crash_count: 1 });
                true
            })
            .unwrap();
        assert!(changed);
        assert!(s1.plugins_rev >= 1);

        let (s2, changed) = store.update_plugins_state(|_| false).unwrap();
        assert!(!changed);
        assert_eq!(s2.plugins_rev, s1.plugins_rev);

        let (s3, changed) = store
            .update_plugins_state(|s| {
                s.plugins.insert("alpha".into(), PluginKvRecord { enabled: false, crash_count: 3 });
                true
            })
            .unwrap();
        assert!(changed);
        assert!(s3.plugins_rev > s1.plugins_rev);
        assert_eq!(store.plugins_state().unwrap(), s3);
    }
}
