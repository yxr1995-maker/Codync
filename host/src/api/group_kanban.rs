//! Per-group project board, persisted in the existing `kv` table. The desktop's group-details
//! workbench edits this board directly; the L4 `project-blackboard` plugin keeps its own workspace
//! SSOT and is deliberately untouched. No schema change: one JSON value per group key.

use crate::api::str_arg;
use crate::hub::Hub;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const KEY_PREFIX: &str = "group_kanban:";
const COLUMNS: [&str; 4] = ["todo", "in_progress", "review", "done"];
const PRIORITIES: [&str; 3] = ["low", "normal", "high"];
const MAX_BOARD_BYTES: usize = 64 * 1024;
const MAX_GOAL_CHARS: usize = 240;
const MAX_TITLE_CHARS: usize = 120;
const MAX_DESCRIPTION_CHARS: usize = 600;
const MAX_OWNER_CHARS: usize = 128;
const MAX_TASKS: usize = 200;
const MAX_ID_CHARS: usize = 64;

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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KanbanBoard {
    pub goal: String,
    pub tasks: Vec<KanbanTask>,
}

fn key(group_id: &str) -> String {
    format!("{KEY_PREFIX}{group_id}")
}

fn validated_group_id(hub: &Hub, body: &Value) -> Result<String> {
    let id = str_arg(body, "groupId")?;
    if id.is_empty() || id.len() > MAX_ID_CHARS || id.contains(['/', '\\', '\0']) || id.contains("..") {
        return Err(anyhow!("invalid `groupId`"));
    }
    let row = hub.store.bot(id)?.ok_or_else(|| anyhow!("group not found"))?;
    if !row.config.is_group() || row.deleted {
        return Err(anyhow!("group not found"));
    }
    Ok(id.to_owned())
}

fn board(hub: &Hub, group_id: &str) -> Result<KanbanBoard> {
    match hub.store.kv_read(&key(group_id))? {
        Some(text) => Ok(serde_json::from_str(&text)?),
        None => Ok(KanbanBoard::default()),
    }
}

fn save(hub: &Hub, group_id: &str, board: &KanbanBoard) -> Result<Value> {
    let text = serde_json::to_string(board)?;
    if text.len() > MAX_BOARD_BYTES {
        return Err(anyhow!("board exceeds the size limit"));
    }
    hub.store.kv_set(&key(group_id), &text)?;
    Ok(json!({ "board": board }))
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

/// Only the desktop's loopback session may read or write a board. Phone channels keep using the
/// L4 plugin's RPC tools, so the new methods stay off the device permission matrix.
pub fn call(hub: &Hub, local: bool, method: &str, body: &Value) -> Result<Option<Value>> {
    if !local {
        return Ok(None);
    }
    match method {
        "groupKanbanGet" => Ok(Some(json!({ "board": board(hub, &validated_group_id(hub, body)?)? }))),
        "groupKanbanSave" => {
            let group_id = validated_group_id(hub, body)?;
            let goal = str_arg(body, "goal")?;
            if goal.chars().count() > MAX_GOAL_CHARS {
                return Err(anyhow!("goal is too long"));
            }
            let tasks: Vec<KanbanTask> = serde_json::from_value(body["tasks"].clone())?;
            if tasks.len() > MAX_TASKS {
                return Err(anyhow!("too many cards"));
            }
            let mut seen = std::collections::HashSet::new();
            for task in &tasks {
                validate_task(hub, &group_id, task)?;
                if !seen.insert(task.id.as_str()) {
                    return Err(anyhow!("duplicate card id"));
                }
            }
            Ok(Some(save(hub, &group_id, &KanbanBoard { goal: goal.to_owned(), tasks })?))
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

    #[test]
    fn a_board_is_isolated_per_group_and_round_trips() {
        let hub = fixture();
        let body = json!({"groupId": "g1", "goal": "Ship", "tasks": [task("c1", "todo", "")]});
        call(&hub, true, "groupKanbanSave", &body).unwrap().unwrap();
        let g1 = call(&hub, true, "groupKanbanGet", &json!({"groupId": "g1"})).unwrap().unwrap();
        let g2 = call(&hub, true, "groupKanbanGet", &json!({"groupId": "g2"})).unwrap().unwrap();
        assert_eq!(g1["board"]["goal"], "Ship");
        assert_eq!(g1["board"]["tasks"][0]["id"], "c1");
        assert_eq!(g2["board"]["tasks"].as_array().unwrap().len(), 0);
        assert_eq!(hub.store.kv_prefix(KEY_PREFIX), vec![key("g1")]);
    }

    #[test]
    fn a_save_replaces_the_board_and_moves_cards_between_columns() {
        let hub = fixture();
        call(&hub, true, "groupKanbanSave", &json!({"groupId": "g1", "goal": "a", "tasks": [task("c1", "todo", "")]}))
            .unwrap();
        call(&hub, true, "groupKanbanSave", &json!({"groupId": "g1", "goal": "b", "tasks": [task("c1", "done", "")]}))
            .unwrap();
        let result = call(&hub, true, "groupKanbanGet", &json!({"groupId": "g1"})).unwrap().unwrap();
        assert_eq!(result["board"]["goal"], "b");
        assert_eq!(result["board"]["tasks"][0]["status"], "done");
    }

    #[test]
    fn a_remote_group_member_can_own_a_card() {
        let hub = fixture();
        let body = json!({"groupId": "g1", "goal": "", "tasks": [task("c1", "todo", "a1@laptop")]});
        call(&hub, true, "groupKanbanSave", &body).unwrap().unwrap();
        let result = call(&hub, true, "groupKanbanGet", &json!({"groupId": "g1"})).unwrap().unwrap();
        assert_eq!(result["board"]["tasks"][0]["owner"], "a1@laptop");
    }

    #[test]
    fn an_unknown_deleted_or_wrong_kind_group_is_rejected() {
        let hub = fixture();
        for id in ["missing", "a1", "../g1", "", "g1/../g2"] {
            assert!(call(&hub, true, "groupKanbanGet", &json!({"groupId": id})).is_err(), "{id}");
        }
        let mut removed = group("g2");
        removed.name = "gone".into();
        hub.store.save_bot(&removed).unwrap();
        hub.store.delete_bot("g2").unwrap();
        assert!(call(&hub, true, "groupKanbanGet", &json!({"groupId": "g2"})).is_err());
    }

    #[test]
    fn invalid_cards_owners_and_limits_are_rejected_without_writing() {
        let hub = fixture();
        let cases = [
            json!({"groupId": "g1", "goal": "", "tasks": [task("c1", "unknown", "")]}),
            json!({"groupId": "g1", "goal": "", "tasks": [task("c1", "todo", "outsider")]}),
            json!({"groupId": "g1", "goal": "", "tasks": [task("c1", "todo", ""), task("c1", "done", "")]}),
            json!({"groupId": "g1", "goal": "", "tasks": [{"id": "c1", "title": "", "status": "todo", "priority": "normal"}]}),
            json!({"groupId": "g1", "goal": "", "tasks": (0..201).map(|i| task(&format!("c{i}"), "todo", "")).collect::<Vec<_>>()}),
            json!({"groupId": "g1", "goal": "x".repeat(241), "tasks": []}),
        ];
        for body in cases {
            assert!(call(&hub, true, "groupKanbanSave", &body).is_err(), "{body}");
        }
        assert_eq!(hub.store.kv_prefix(KEY_PREFIX), [] as [String; 0]);
    }

    #[test]
    fn a_remote_device_cannot_touch_a_board() {
        let hub = fixture();
        assert_eq!(call(&hub, false, "groupKanbanGet", &json!({"groupId": "g1"})).unwrap(), None);
        assert_eq!(call(&hub, false, "groupKanbanSave", &json!({"groupId": "g1"})).unwrap(), None);
    }
}
