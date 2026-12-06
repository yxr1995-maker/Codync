//! Per-group project board, persisted in the existing `kv` table. The desktop's group-details
//! workbench edits this board directly; the L4 `project-blackboard` plugin keeps its own workspace
//! SSOT and is deliberately untouched. No schema change: one JSON value per group key, stamped with
//! a `revision` the caller may guard its save with (compare-and-set, conflict answered with the
//! current record). A record written before the revision (or the announcement and criteria) existed
//! still reads: the missing fields take their defaults.

use crate::api::{revision_arg, str_arg, validated_group_id};
use crate::hub::Hub;
use anyhow::{Result, anyhow};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const KEY_PREFIX: &str = "group_kanban:";
const COLUMNS: [&str; 4] = ["todo", "in_progress", "review", "done"];
const PRIORITIES: [&str; 3] = ["low", "normal", "high"];
const MAX_BOARD_BYTES: usize = 64 * 1024;
const MAX_GOAL_CHARS: usize = 240;
const MAX_ANNOUNCEMENT_CHARS: usize = 2000;
const MAX_TITLE_CHARS: usize = 120;
const MAX_DESCRIPTION_CHARS: usize = 600;
const MAX_OWNER_CHARS: usize = 128;
const MAX_TASKS: usize = 200;
const MAX_CHECKLIST: usize = 50;
const MAX_ID_CHARS: usize = 64;

/// The first revision a record without one starts at (the shape before revision stamps existed).
fn default_revision() -> u64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KanbanTask {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: String,
    pub owner: String,
    pub priority: String,
}

/// One acceptance criterion: a wording the group ticked off, or didn't.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChecklistItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KanbanBoard {
    /// Bumped on every save; a caller that names it writes only over that revision.
    #[serde(default = "default_revision")]
    pub revision: u64,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub announcement: String,
    #[serde(default)]
    pub checklist: Vec<ChecklistItem>,
    #[serde(default)]
    pub tasks: Vec<KanbanTask>,
}

impl Default for KanbanBoard {
    fn default() -> Self {
        Self {
            revision: default_revision(),
            goal: String::new(),
            announcement: String::new(),
            checklist: Vec::new(),
            tasks: Vec::new(),
        }
    }
}

fn key(group_id: &str) -> String {
    format!("{KEY_PREFIX}{group_id}")
}

pub(crate) fn kv_read_tx(tx: &rusqlite::Transaction<'_>, k: &str) -> Result<Option<String>> {
    Ok(tx.query_row("SELECT v FROM kv WHERE k = ?", [k], |r| r.get(0)).optional()?)
}

pub(crate) fn kv_write_tx(tx: &rusqlite::Transaction<'_>, k: &str, v: &str) -> Result<()> {
    tx.execute("INSERT INTO kv(k, v) VALUES(?1, ?2) ON CONFLICT(k) DO UPDATE SET v = ?2", params![k, v])?;
    Ok(())
}

fn board(hub: &Hub, group_id: &str) -> Result<KanbanBoard> {
    match hub.store.kv_read(&key(group_id))? {
        Some(text) => Ok(serde_json::from_str(&text)?),
        None => Ok(KanbanBoard::default()),
    }
}

/// Writes `board` as the group's record under the next revision. With `expected`, the write only
/// happens over that revision; any other answer carries the current record for the caller to reload.
fn save(hub: &Hub, group_id: &str, board: KanbanBoard, expected: Option<u64>) -> Result<Value> {
    hub.store.with_immediate(|tx| {
        let current = match kv_read_tx(tx, &key(group_id))? {
            Some(text) => serde_json::from_str::<KanbanBoard>(&text)?,
            None => KanbanBoard::default(),
        };
        if expected.is_some_and(|revision| revision != current.revision) {
            return Ok(json!({ "conflict": true, "current": current }));
        }
        let next = KanbanBoard { revision: current.revision + 1, ..board };
        let text = serde_json::to_string(&next)?;
        if text.len() > MAX_BOARD_BYTES {
            return Err(anyhow!("board exceeds the size limit"));
        }
        kv_write_tx(tx, &key(group_id), &text)?;
        Ok(json!({ "board": next }))
    })
}

fn validate_task(hub: &Hub, group_id: &str, task: &KanbanTask) -> Result<()> {
    if task.id.is_empty() || task.id.len() > MAX_ID_CHARS || task.id.contains(['/', '\\', '\0']) {
        return Err(anyhow!("invalid card id"));
    }
    if task.title.trim().is_empty() || task.title.chars().count() > MAX_TITLE_CHARS {
        return Err(anyhow!("invalid card title"));
    }
    if task.description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(anyhow!("card description is too long"));
    }
    if !COLUMNS.contains(&task.status.as_str()) {
        return Err(anyhow!("invalid card status"));
    }
    if !PRIORITIES.contains(&task.priority.as_str()) {
        return Err(anyhow!("invalid card priority"));
    }
    if task.owner.chars().count() > MAX_OWNER_CHARS {
        return Err(anyhow!("card owner is too long"));
    }
    if !task.owner.is_empty() {
        let group = hub.store.bot(group_id)?.ok_or_else(|| anyhow!("group not found"))?;
        if !group.config.members.contains(&task.owner) {
            return Err(anyhow!("card owner is not a member of this group"));
        }
    }
    Ok(())
}

/// Validates the board body's fields that don't need the store, and the tasks against the group.
fn validated_board(hub: &Hub, group_id: &str, body: &Value) -> Result<KanbanBoard> {
    let goal = str_arg(body, "goal")?;
    if goal.chars().count() > MAX_GOAL_CHARS {
        return Err(anyhow!("goal is too long"));
    }
    let announcement = match body.get("announcement") {
        None => String::new(),
        Some(value) => value.as_str().ok_or_else(|| anyhow!("`announcement` must be a string"))?.to_owned(),
    };
    if announcement.chars().count() > MAX_ANNOUNCEMENT_CHARS {
        return Err(anyhow!("announcement is too long"));
    }
    let checklist: Vec<ChecklistItem> = match body.get("checklist") {
        None => Vec::new(),
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| anyhow!("invalid `checklist`"))?,
    };
    if checklist.len() > MAX_CHECKLIST {
        return Err(anyhow!("too many criteria"));
    }
    let mut seen_criteria = std::collections::HashSet::new();
    for item in &checklist {
        if item.id.is_empty() || item.id.len() > MAX_ID_CHARS || item.id.contains(['/', '\\', '\0']) {
            return Err(anyhow!("invalid criterion id"));
        }
        if item.title.trim().is_empty() || item.title.chars().count() > MAX_TITLE_CHARS {
            return Err(anyhow!("invalid criterion title"));
        }
        if !seen_criteria.insert(item.id.as_str()) {
            return Err(anyhow!("duplicate criterion id"));
        }
    }
    let tasks: Vec<KanbanTask> = serde_json::from_value(body["tasks"].clone())?;
    if tasks.len() > MAX_TASKS {
        return Err(anyhow!("too many cards"));
    }
    let mut seen = std::collections::HashSet::new();
    for task in &tasks {
        validate_task(hub, group_id, task)?;
        if !seen.insert(task.id.as_str()) {
            return Err(anyhow!("duplicate card id"));
        }
    }
    Ok(KanbanBoard {
        revision: default_revision(),
        goal: goal.to_owned(),
        announcement,
        checklist,
        tasks,
    })
}

pub fn call(hub: &Hub, method: &str, body: &Value) -> Result<Option<Value>> {
    match method {
        "groupKanbanGet" => Ok(Some(json!({ "board": board(hub, &validated_group_id(hub, body)?)? }))),
        "groupKanbanSave" => {
            let group_id = validated_group_id(hub, body)?;
            let board = validated_board(hub, &group_id, body)?;
            Ok(Some(save(hub, &group_id, board, revision_arg(body)?)?))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Hub;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Store};
    use serde_json::json;

    fn group(id: &str) -> BotConfig {
        serde_json::from_value(json!({
            "id": id, "name": id, "kind": "group", "members": ["a1", "a1@laptop"], "backend": "claude"
        }))
        .expect("a group")
    }

    fn agent(id: &str) -> BotConfig {
        serde_json::from_value(json!({"id": id, "name": id, "backend": "claude"})).expect("an agent")
    }

    fn fixture() -> std::sync::Arc<Hub> {
        let dir = std::env::temp_dir().join(format!("codync-kanban-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let hub = Hub::new(
            Store::open(&dir.join("t.db")).expect("a store"),
            "kanban-test".into(),
            Identity::load_or_create(&dir).expect("an identity"),
            "test".into(),
            0,
        );
        hub.store.save_bot(&group("g1")).unwrap();
        hub.store.save_bot(&group("g2")).unwrap();
        hub.store.save_bot(&agent("a1")).unwrap();
        hub
    }

    fn task(id: &str, status: &str, owner: &str) -> Value {
        json!({"id": id, "title": "Card", "description": "", "status": status, "owner": owner, "priority": "normal"})
    }

    fn criterion(id: &str, title: &str, done: bool) -> Value {
        json!({"id": id, "title": title, "done": done})
    }

    fn get(hub: &Hub, group: &str) -> Value {
        call(hub, "groupKanbanGet", &json!({"groupId": group})).unwrap().unwrap()
    }

    fn save(hub: &Hub, body: Value) -> Value {
        call(hub, "groupKanbanSave", &body).unwrap().unwrap()
    }

    #[test]
    fn a_board_is_isolated_per_group_and_round_trips() {
        let hub = fixture();
        let body = json!({
            "groupId": "g1", "goal": "Ship", "announcement": "Friday demo", "checklist": [criterion("k1", "Tests pass", false)],
            "tasks": [task("c1", "todo", "")]
        });
        save(&hub, body);
        let g1 = get(&hub, "g1");
        let g2 = get(&hub, "g2");
        assert_eq!(g1["board"]["goal"], "Ship");
        assert_eq!(g1["board"]["announcement"], "Friday demo");
        assert_eq!(g1["board"]["checklist"][0]["title"], "Tests pass");
        assert_eq!(g1["board"]["tasks"][0]["id"], "c1");
        assert_eq!(g2["board"]["tasks"].as_array().unwrap().len(), 0);
        assert_eq!(hub.store.kv_prefix(KEY_PREFIX), vec![key("g1")]);
    }

    #[test]
    fn a_save_replaces_the_board_and_moves_cards_between_columns() {
        let hub = fixture();
        save(&hub, json!({"groupId": "g1", "goal": "a", "tasks": [task("c1", "todo", "")]}));
        save(&hub, json!({"groupId": "g1", "goal": "b", "tasks": [task("c1", "done", "")]}));
        let result = get(&hub, "g1");
        assert_eq!(result["board"]["goal"], "b");
        assert_eq!(result["board"]["tasks"][0]["status"], "done");
    }

    #[test]
    fn a_remote_group_member_can_own_a_card() {
        let hub = fixture();
        save(&hub, json!({"groupId": "g1", "goal": "", "tasks": [task("c1", "todo", "a1@laptop")]}));
        assert_eq!(get(&hub, "g1")["board"]["tasks"][0]["owner"], "a1@laptop");
    }

    #[test]
    fn a_record_from_before_revisions_criteria_and_announcements_reads_with_defaults() {
        let hub = fixture();
        hub.store.kv_set(&key("g1"), r#"{"goal":"old","tasks":[{"id":"c1","title":"Card","description":"","status":"todo","owner":"","priority":"normal"}]}"#)
            .unwrap();
        let result = get(&hub, "g1");
        assert_eq!(result["board"]["revision"], 1);
        assert_eq!(result["board"]["goal"], "old");
        assert_eq!(result["board"]["announcement"], "");
        assert_eq!(result["board"]["checklist"], json!([]));
        assert_eq!(result["board"]["tasks"][0]["id"], "c1");
    }

    #[test]
    fn a_save_naming_the_revision_it_read_writes_the_next_one() {
        let hub = fixture();
        let first = save(&hub, json!({"groupId": "g1", "revision": 1, "goal": "a", "tasks": []}));
        assert_eq!(first["board"]["revision"], 2);
        let second = save(&hub, json!({"groupId": "g1", "revision": 2, "goal": "b", "tasks": []}));
        assert_eq!(second["board"]["revision"], 3);
        assert_eq!(get(&hub, "g1")["board"]["goal"], "b");
    }

    #[test]
    fn a_stale_revision_conflicts_and_returns_the_current_board() {
        let hub = fixture();
        save(&hub, json!({"groupId": "g1", "revision": 1, "goal": "theirs", "tasks": []}));
        let conflict = save(&hub, json!({"groupId": "g1", "revision": 1, "goal": "mine", "tasks": []}));
        assert_eq!(conflict["conflict"], true);
        assert_eq!(conflict["current"]["goal"], "theirs");
        assert_eq!(conflict["current"]["revision"], 2);
        assert_eq!(get(&hub, "g1")["board"]["goal"], "theirs", "the conflicting save wrote nothing");
    }

    #[test]
    fn a_save_without_a_revision_stays_the_plain_overwrite() {
        let hub = fixture();
        let first = save(&hub, json!({"groupId": "g1", "goal": "a", "tasks": []}));
        let second = save(&hub, json!({"groupId": "g1", "goal": "b", "tasks": []}));
        assert_eq!(first["board"]["revision"], 2);
        assert_eq!(second["board"]["revision"], 3);
        assert_eq!(get(&hub, "g1")["board"]["goal"], "b");
    }

    #[test]
    fn a_checklist_toggles_and_announcement_edits_round_trip() {
        let hub = fixture();
        save(&hub, json!({
            "groupId": "g1", "goal": "", "announcement": "One", "checklist": [criterion("k1", "A", false), criterion("k2", "B", true)]
        , "tasks": []}));
        let board = get(&hub, "g1");
        assert_eq!(board["board"]["checklist"][1]["done"], true);
        save(&hub, json!({
            "groupId": "g1", "goal": "", "announcement": "", "checklist": [criterion("k1", "A", true)]
        , "tasks": []}));
        let updated = get(&hub, "g1");
        assert_eq!(updated["board"]["announcement"], "");
        assert_eq!(updated["board"]["checklist"].as_array().unwrap().len(), 1);
        assert_eq!(updated["board"]["checklist"][0]["done"], true);
    }

    #[test]
    fn an_unknown_deleted_or_wrong_kind_group_is_rejected() {
        let hub = fixture();
        for id in ["missing", "a1", "../g1", "", "g1/../g2"] {
            assert!(call(&hub, "groupKanbanGet", &json!({"groupId": id})).is_err(), "{id}");
        }
        let mut removed = group("g2");
        removed.name = "gone".into();
        hub.store.save_bot(&removed).unwrap();
        hub.store.delete_bot("g2").unwrap();
        assert!(call(&hub, "groupKanbanGet", &json!({"groupId": "g2"})).is_err());
    }

    #[test]
    fn invalid_cards_owners_criteria_and_limits_are_rejected_without_writing() {
        let hub = fixture();
        let cases = [
            json!({"groupId": "g1", "goal": "", "tasks": [task("c1", "unknown", "")]}),
            json!({"groupId": "g1", "goal": "", "tasks": [task("c1", "todo", "outsider")]}),
            json!({"groupId": "g1", "goal": "", "tasks": [task("c1", "todo", ""), task("c1", "done", "")]}),
            json!({"groupId": "g1", "goal": "", "tasks": [{"id": "c1", "title": "", "status": "todo", "priority": "normal"}]}),
            json!({"groupId": "g1", "goal": "", "tasks": (0..201).map(|i| task(&format!("c{i}"), "todo", "")).collect::<Vec<_>>()}),
            json!({"groupId": "g1", "goal": "x".repeat(241), "tasks": []}),
            json!({"groupId": "g1", "goal": "", "announcement": "x".repeat(2001), "tasks": []}),
            json!({"groupId": "g1", "goal": "", "checklist": [criterion("k1", "", false)], "tasks": []}),
            json!({"groupId": "g1", "goal": "", "checklist": [criterion("k1", "A", false), criterion("k1", "B", false)], "tasks": []}),
            json!({"groupId": "g1", "goal": "", "checklist": (0..51).map(|i| criterion(&format!("k{i}"), "A", false)).collect::<Vec<_>>(), "tasks": []}),
            json!({"groupId": "g1", "goal": "", "tasks": [], "revision": "one"}),
            json!({"groupId": "g1", "goal": "", "announcement": 7, "tasks": []}),
        ];
        for body in cases {
            assert!(call(&hub, "groupKanbanSave", &body).is_err(), "{body}");
        }
        assert_eq!(hub.store.kv_prefix(KEY_PREFIX), [] as [String; 0]);
    }
}