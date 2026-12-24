//! Bundled plugin seeding (`group-watchdog`) and sanitized group task summaries for gentle nudges.

use crate::hub::Hub;
use crate::store::Store;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

pub const GROUP_WATCHDOG_PLUGIN_ID: &str = "group-watchdog";
const BUNDLED_SEEDED_KEY: &str = "bundled_plugins_seeded_v1";

const GROUP_WATCHDOG_MANIFEST: &str = include_str!("../../../plugins/group-watchdog/plugin.json");
const GROUP_WATCHDOG_RUN_SH: &str = include_str!("../../../plugins/group-watchdog/bin/run.sh");
const GROUP_WATCHDOG_PLUGIN_PY: &str = include_str!("../../../plugins/group-watchdog/bin/plugin.py");

/// Strictly numeric/boolean summary of unfinished group tasks (no raw titles or chat text).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GroupTaskSummary {
    pub(crate) kanban_todo: usize,
    pub(crate) kanban_checklist: usize,
    pub(crate) active_work: usize,
    pub(crate) total: usize,
    pub(crate) kanban_revision: u64,
    pub(crate) chat_paused: bool,
    pub(crate) tripped: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawKanbanBoard {
    revision: u64,
    checklist: Vec<RawChecklistItem>,
    tasks: Vec<RawKanbanTask>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawChecklistItem {
    done: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawKanbanTask {
    status: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RawWorkTask {
    status: String,
    #[serde(default)]
    chat: serde_json::Value,
}

impl RawWorkTask {
    fn group_id(&self) -> Option<&str> {
        self.chat.get("group").and_then(|group| group.get("id")).and_then(serde_json::Value::as_str)
    }
}

fn load_seeded(store: &Store) -> Result<BTreeSet<String>> {
    match store.kv_read(BUNDLED_SEEDED_KEY)? {
        Some(raw) => serde_json::from_str(&raw).context("reading bundled plugins seeded set"),
        None => Ok(BTreeSet::new()),
    }
}

fn save_seeded(store: &Store, seeded: &BTreeSet<String>) -> Result<()> {
    store.kv_set(BUNDLED_SEEDED_KEY, &serde_json::to_string(seeded)?)
}

fn write_bundled_watchdog(staging: &Path) -> Result<()> {
    let bin = staging.join("bin");
    std::fs::create_dir_all(&bin).with_context(|| format!("creating {}", bin.display()))?;
    std::fs::create_dir_all(staging.join("data"))
        .with_context(|| format!("creating data dir in {}", staging.display()))?;
    std::fs::write(staging.join("plugin.json"), GROUP_WATCHDOG_MANIFEST)
        .with_context(|| format!("writing plugin.json in {}", staging.display()))?;
    let run_sh = bin.join("run.sh");
    let plugin_py = bin.join("plugin.py");
    std::fs::write(&run_sh, GROUP_WATCHDOG_RUN_SH).with_context(|| format!("writing {}", run_sh.display()))?;
    std::fs::write(&plugin_py, GROUP_WATCHDOG_PLUGIN_PY).with_context(|| format!("writing {}", plugin_py.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for script in [&run_sh, &plugin_py] {
            let mut perms = std::fs::metadata(script)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(script, perms)?;
        }
    }
    Ok(())
}

/// Seeds bundled plugins once on initial setup so `group-watchdog` defaults to enabled on first run,
/// while preserving any subsequent user disable or uninstall decision.
pub(crate) fn ensure_bundled_plugins(root: &Path, store: &Store) -> Result<()> {
    if std::env::var_os("CODYNC_BUNDLED_PLUGINS").is_some_and(|v| v == "off") {
        return Ok(());
    }
    let mut seeded = load_seeded(store)?;
    if seeded.contains(GROUP_WATCHDOG_PLUGIN_ID) {
        return Ok(());
    }

    let dest = root.join(GROUP_WATCHDOG_PLUGIN_ID);
    let already_recorded = store.plugins_state()?.plugins.contains_key(GROUP_WATCHDOG_PLUGIN_ID);
    if already_recorded || std::fs::symlink_metadata(&dest).is_ok() {
        seeded.insert(GROUP_WATCHDOG_PLUGIN_ID.to_owned());
        save_seeded(store, &seeded)?;
        return Ok(());
    }

    if let Ok(meta) = std::fs::symlink_metadata(root) {
        ensure!(!meta.file_type().is_symlink() && meta.is_dir(), "plugins root must be a real directory");
    } else {
        std::fs::create_dir_all(root).with_context(|| format!("creating plugins root {}", root.display()))?;
    }

    let staging = root.join(format!(".seed-{GROUP_WATCHDOG_PLUGIN_ID}-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        write_bundled_watchdog(&staging)?;
        let _verified = super::manifest::load_and_verify(&staging, Some(GROUP_WATCHDOG_PLUGIN_ID))?;
        std::fs::rename(&staging, &dest).with_context(|| format!("activating bundled plugin {}", dest.display()))?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(err);
    }

    seeded.insert(GROUP_WATCHDOG_PLUGIN_ID.to_owned());
    save_seeded(store, &seeded)
}

/// Computes strictly numeric/boolean unfinished task counts for `group_id` (no text/titles leave the store).
pub(crate) fn group_unfinished_summary(hub: &Hub, group_id: &str) -> Option<GroupTaskSummary> {
    let row = hub.store.bot(group_id).ok().flatten().filter(|r| !r.deleted && r.config.is_group())?;
    if row.config.conversation.is_some() {
        return None;
    }

    let (kanban_todo, kanban_checklist, kanban_revision) = hub
        .store
        .kv_get(&format!("group_kanban:{group_id}"))
        .and_then(|raw| serde_json::from_str::<RawKanbanBoard>(&raw).ok())
        .map_or((0, 0, 0), |board| {
            let todo = board.tasks.iter().filter(|t| t.status != "done").count();
            let checklist = board.checklist.iter().filter(|c| !c.done).count();
            (todo, checklist, board.revision)
        });

    let mut active_work = 0usize;
    for member_id in &row.config.members {
        if crate::network::is_remote_address(member_id) {
            continue;
        }
        let Some(raw_work) = hub.store.kv_get(&format!("work.{member_id}")) else {
            continue;
        };
        let Ok(tasks) = serde_json::from_str::<Vec<RawWorkTask>>(&raw_work) else {
            continue;
        };
        active_work = active_work.saturating_add(
            tasks
                .iter()
                .filter(|t| {
                    !matches!(t.status.as_str(), "done" | "failed" | "stopped") && t.group_id() == Some(group_id)
                })
                .count(),
        );
    }

    let chat_paused = crate::api::group_meta::stored(hub, group_id).chat_paused;
    let tripped = hub.groups.is_tripped(group_id);
    let total = kanban_todo.saturating_add(kanban_checklist).saturating_add(active_work);

    Some(GroupTaskSummary { kanban_todo, kanban_checklist, active_work, total, kanban_revision, chat_paused, tripped })
}

/// Formats a fixed controlled gentle-nudge notice strictly from validated `kind` and live `unfinished_count`.
pub(crate) fn format_gentle_nudge_notice(kind: &str, unfinished_count: usize) -> Option<(&'static str, String)> {
    if unfinished_count == 0 {
        return None;
    }
    match kind {
        "paused" => Some((
            "gentle_nudge_paused",
            format!(
                "💡 [Watchdog] 群聊当前已暂停讨论，仍有 {unfinished_count} 项未完成任务。如需继续推进，请恢复群聊或发送新消息。"
            ),
        )),
        "stalled" => Some((
            "gentle_nudge_stalled",
            format!(
                "💡 [Watchdog] 群聊推进趋缓，当前仍有 {unfinished_count} 项未完成任务待处理。可聚焦未完成项继续推进。"
            ),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, PluginKvRecord};
    use serde_json::json;

    #[test]
    fn work_summary_tolerates_own_string_chat_and_counts_only_active_group_tasks() {
        let dir = std::env::temp_dir().join(format!("codync-bundled-work-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let member_cfg: BotConfig = serde_json::from_value(json!({
            "id": "m1", "name": "Member One", "backend": "claude", "cwd": dir.to_string_lossy()
        }))
        .unwrap();
        let group_cfg: BotConfig = serde_json::from_value(json!({
            "id": "g1", "name": "Group One", "kind": "group", "members": ["m1"]
        }))
        .unwrap();
        store.save_bot(&member_cfg).unwrap();
        store.save_bot(&group_cfg).unwrap();

        let identity = Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "test-host".into(), identity, "test".into(), 0);
        hub.store
            .kv_set(
                "work.m1",
                &json!([
                    {"id": "w_own", "title": "Own work", "status": "working", "chat": "own"},
                    {"id": "w_g1_a", "title": "Group active", "status": "working", "chat": {"group": {"id": "g1", "name": "Group One"}}},
                    {"id": "w_g1_b", "title": "Group wait", "status": "waiting", "chat": {"group": {"id": "g1", "name": "Group One"}}},
                    {"id": "w_g1_done", "title": "Group done", "status": "done", "chat": {"group": {"id": "g1", "name": "Group One"}}},
                    {"id": "w_g2", "title": "Other group", "status": "working", "chat": {"group": {"id": "g2", "name": "Group Two"}}}
                ])
                .to_string(),
            )
            .unwrap();

        let summary = group_unfinished_summary(&hub, "g1").expect("group summary");
        assert_eq!(summary.active_work, 2);
        assert_eq!(summary.total, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn group_unfinished_summary_counts_real_live_tasks_and_ignores_kanban_stale_items() {
        let dir = std::env::temp_dir().join(format!("codync-bundled-live-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let member_cfg: BotConfig = serde_json::from_value(json!({
            "id": "m1", "name": "Member One", "backend": "claude", "cwd": dir.to_string_lossy()
        }))
        .unwrap();
        let group_cfg: BotConfig = serde_json::from_value(json!({
            "id": "g1", "name": "Group One", "kind": "group", "members": ["m1"]
        }))
        .unwrap();
        store.save_bot(&member_cfg).unwrap();
        store.save_bot(&group_cfg).unwrap();

        store
            .kv_set(
                "group_kanban:g1",
                &json!({
                    "revision": 9,
                    "tasks": [{"id": "stale-board", "status": "todo"}],
                    "checklist": [{"done": false}]
                })
                .to_string(),
            )
            .unwrap();
        let group_chat = json!({"group": {"id": "g1", "name": "Group One"}});
        let initial = vec![
            json!({"id": "w1", "title": "Never started", "status": "working", "began": false, "chat": group_chat}),
            json!({"id": "w2", "title": "Waiting retry", "status": "waiting", "began": false, "chat": group_chat}),
            json!({"id": "w3", "title": "Failed", "status": "failed", "chat": group_chat}),
            json!({"id": "w4", "title": "Other group", "status": "working", "chat": {"group": {"id": "g2"}}}),
        ];
        store.kv_set("work.m1", &serde_json::to_string(&initial).unwrap()).unwrap();
        let identity = Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "test-host".into(), identity, "test".into(), 0);

        let summary = group_unfinished_summary(&hub, "g1").expect("group summary");
        assert_eq!(summary.active_work, 2, "only live group tasks, including began=false, are counted");
        assert_eq!(summary.total, 4, "kanban stale items are separate from real live tasks");
        assert_eq!(summary.kanban_todo, 1);
        assert_eq!(summary.kanban_checklist, 1);

        let mut retried = initial.clone();
        retried[0]["status"] = json!("waiting");
        retried[0]["began"] = json!(false);
        retried[1]["status"] = json!("working");
        retried[1]["thread"] = json!("thread-2");
        hub.store.kv_set("work.m1", &serde_json::to_string(&retried).unwrap()).unwrap();
        let during_retry = group_unfinished_summary(&hub, "g1").expect("group summary");
        assert_eq!(during_retry.active_work, 2, "reclaiming and retrying never inflates or drops the count");
        assert_eq!(during_retry.total, 4);

        retried[0]["status"] = json!("failed");
        retried[1]["status"] = json!("failed");
        hub.store.kv_set("work.m1", &serde_json::to_string(&retried).unwrap()).unwrap();
        let after_failure = group_unfinished_summary(&hub, "g1").expect("group summary");
        assert_eq!(after_failure.active_work, 0, "terminal failure removes the real task exactly once");
        assert_eq!(after_failure.total, 2, "only the stale kanban board items remain");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_bundled_plugins_respects_legacy_recorded_state_without_extracting() {
        let dir = std::env::temp_dir().join(format!("codync-bundled-legacy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        store
            .update_plugins_state(|state| {
                state
                    .plugins
                    .insert(GROUP_WATCHDOG_PLUGIN_ID.to_owned(), PluginKvRecord { enabled: false, crash_count: 0 });
                true
            })
            .unwrap();

        ensure_bundled_plugins(&dir, &store).unwrap();
        assert!(!dir.join(GROUP_WATCHDOG_PLUGIN_ID).exists(), "must not re-extract when legacy KV record exists");
        let seeded = load_seeded(&store).unwrap();
        assert!(seeded.contains(GROUP_WATCHDOG_PLUGIN_ID));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
