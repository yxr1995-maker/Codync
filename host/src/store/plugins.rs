//! Durable plugin state in SQLite KV: enabled flags, crash counts, and monotonic `plugins_rev`.

use super::Store;
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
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

    /// Atomically mutates durable plugin state inside a single SQLite `IMMEDIATE` transaction,
    /// bumping global `rev` and `plugins_rev` monotonically without read-modify-write races.
    pub fn update_plugins_state(
        &self,
        mutate: impl FnOnce(&mut PluginsKvState) -> bool,
    ) -> Result<(PluginsKvState, bool)> {
        self.with_immediate(|tx| {
            let existing: Option<String> =
                tx.query_row("SELECT v FROM kv WHERE k = ?1", [KEY], |r| r.get(0)).optional()?;
            let mut current =
                existing.map(|raw| serde_json::from_str::<PluginsKvState>(&raw)).transpose()?.unwrap_or_default();
            if !mutate(&mut current) {
                return Ok((current, false));
            }
            let revision = super::next_rev(tx)?;
            let rev = u64::try_from(revision).unwrap_or(0);
            current.plugins_rev = rev.max(current.plugins_rev.saturating_add(1));
            let encoded = serde_json::to_string(&current)?;
            tx.execute(
                "INSERT INTO kv(k, v) VALUES(?1, ?2) ON CONFLICT(k) DO UPDATE SET v = ?2",
                params![KEY, encoded],
            )?;
            Ok((current, true))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};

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

    #[test]
    fn concurrent_updates_preserve_all_plugins_and_monotonic_revs() {
        const WORKERS: usize = 16;
        let store = Arc::new(crate::store::tests::temp_store());
        let initial_rev = store.plugins_state().unwrap().plugins_rev;
        let barrier = Arc::new(Barrier::new(WORKERS));

        let revs: Vec<u64> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..WORKERS)
                .map(|idx| {
                    let store = Arc::clone(&store);
                    let barrier = Arc::clone(&barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        let id = format!("plugin-{idx:02}");
                        let expected = PluginKvRecord {
                            enabled: idx.is_multiple_of(2),
                            crash_count: u32::try_from(idx + 1).unwrap(),
                        };
                        let (updated, changed) = store
                            .update_plugins_state(|state| {
                                state.plugins.insert(id, expected);
                                true
                            })
                            .unwrap();
                        assert!(changed);
                        updated.plugins_rev
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        let final_state = store.plugins_state().unwrap();
        assert_eq!(final_state.plugins.len(), WORKERS);
        for idx in 0..WORKERS {
            let id = format!("plugin-{idx:02}");
            let rec = final_state.plugins.get(&id).expect("no concurrent update lost");
            assert_eq!(rec.enabled, idx.is_multiple_of(2));
            assert_eq!(rec.crash_count, u32::try_from(idx + 1).unwrap());
        }

        let unique_revs: HashSet<u64> = revs.iter().copied().collect();
        assert_eq!(unique_revs.len(), WORKERS, "expected {WORKERS} unique revisions, got {revs:?}");
        assert_eq!(final_state.plugins_rev, initial_rev + u64::try_from(WORKERS).unwrap());
    }
}
