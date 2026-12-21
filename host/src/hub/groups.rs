//! Group chats as the hub keeps them: what a busy one shows, and the groups a deleted bot leaves.

use super::{BotStatus, Hub, Runtime};
use crate::LockExt;
use crate::store::BotConfig;
use anyhow::Result;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupActivity {
    pub id: String,
    pub bot_id: String,
    pub group_id: String,
    pub turn_id: Option<i64>,
    pub task_id: Option<String>,
    pub status: ActivityStatus,
    pub title: Option<String>,
    pub activity: String,
    pub started_at: Option<i64>,
}

/// The group snapshot distinguishes queued tasks without adding a bot-wide status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivityStatus {
    Working,
    Queued,
    NeedsYou,
}

impl ActivityStatus {
    fn bot_status(self) -> BotStatus {
        match self {
            Self::NeedsYou => BotStatus::NeedsYou,
            Self::Working | Self::Queued => BotStatus::Working,
        }
    }
}

fn member_activity(name: &str, activity: &str) -> String {
    if activity.is_empty() { name.to_owned() } else { format!("{name}: {activity}") }
}

impl Hub {
    /// A group's activities, each bound to this group's id and the concrete member turn.
    pub fn group_activities(&self, group: &BotConfig) -> Vec<GroupActivity> {
        let mut activities = {
            let runtime = self.runtime.locked();
            group
                .members
                .iter()
                .filter_map(|member| {
                    let turn = crate::chat::group::chats::id(&group.id, member);
                    let runtime = runtime.get(&turn)?;
                    (runtime.turn_runs() && runtime.lane.as_ref().is_some_and(|lane| lane.chat == group.id)).then(
                        || GroupActivity {
                            id: format!("{turn}:{}", runtime.turn_id.unwrap_or_default()),
                            bot_id: member.clone(),
                            group_id: group.id.clone(),
                            turn_id: runtime.turn_id,
                            task_id: None,
                            status: if runtime.status == BotStatus::NeedsYou {
                                ActivityStatus::NeedsYou
                            } else {
                                ActivityStatus::Working
                            },
                            title: None,
                            activity: member_activity(&self.bot_name(member), &runtime.activity),
                            started_at: runtime.started_at,
                        },
                    )
                })
                .collect::<Vec<_>>()
        };
        for member in &group.members {
            for task in crate::chat::work::group_task_activities(self, member, &group.id) {
                let activity = if task.activity.is_empty() { &task.title } else { &task.activity };
                activities.push(GroupActivity {
                    id: format!("task:{}:{}", task.bot_id, task.task_id),
                    bot_id: task.bot_id.clone(),
                    group_id: task.group_id,
                    turn_id: None,
                    task_id: Some(task.task_id),
                    status: task.status,
                    title: Some(task.title.clone()),
                    activity: member_activity(&self.bot_name(&task.bot_id), activity),
                    started_at: task.started_at,
                });
            }
        }
        for (member, activity, started_at, id) in self.groups.remote_activities(&group.id) {
            activities.push(GroupActivity {
                id: format!("remote:{}:{member}:{id}", group.id),
                bot_id: member.clone(),
                group_id: group.id.clone(),
                turn_id: None,
                task_id: None,
                status: ActivityStatus::Working,
                title: None,
                activity: member_activity(&self.bot_name(&member), &activity),
                started_at: Some(started_at),
            });
        }
        activities.sort_by(|a, b| {
            a.started_at.unwrap_or(i64::MAX).cmp(&b.started_at.unwrap_or(i64::MAX)).then_with(|| a.id.cmp(&b.id))
        });
        activities
    }

    /// A group is busy while one of its members works in it: legacy fields represent the oldest active turn.
    pub fn group_runtime(&self, group: &BotConfig) -> Runtime {
        self.group_runtime_for_snapshot(group, &self.group_activities(group))
    }

    pub(super) fn group_runtime_for_snapshot(&self, group: &BotConfig, activities: &[GroupActivity]) -> Runtime {
        if let Some(activity) = activities.first() {
            return Runtime {
                status: activity.status.bot_status(),
                activity: activity.activity.clone(),
                started_at: activity.started_at,
                lane: Some(crate::store::Lane::main(&group.id)),
                ..Runtime::default()
            };
        }
        if self.groups.is_running(&group.id) {
            return Runtime {
                status: BotStatus::Working,
                lane: Some(crate::store::Lane::main(&group.id)),
                ..Runtime::default()
            };
        }
        Runtime::default()
    }

    /// Takes bot `id` out of every group it was in; what it said there stays. Its conversations with one other side
    /// go with it. Each group is read again under the lock, so an edit or a section rename since this scan isn't
    /// written back.
    pub(super) fn leave_groups(&self, id: &str) -> Result<()> {
        crate::chat::team::conversation::forget_bot(self, id);
        for conversation in crate::chat::team::conversation::of(&self.store, id) {
            self.delete_bot(&conversation)?;
        }
        let groups: Vec<String> =
            self.store.bots()?.into_iter().filter(|r| !r.deleted && r.config.is_group()).map(|r| r.config.id).collect();
        for group in groups {
            let left = {
                let _g = self.emit_lock.locked();
                match self.store.bot(&group)?.filter(|r| !r.deleted) {
                    Some(mut row) if row.config.members.iter().any(|m| m == id) => {
                        row.config.members.retain(|m| m != id);
                        self.store.save_bot(&row.config)?;
                        true
                    }
                    _ => false,
                }
            };
            if left {
                crate::chat::group::chats::forget(self, &group, id);
                self.emit_bot(&group);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::hub::Hub;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Store};
    use serde_json::json;

    fn activity_hub() -> std::sync::Arc<Hub> {
        let hub = crate::chat::calls::context::tests::hub();
        for value in [
            json!({"id": "a", "name": "A", "backend": "claude"}),
            json!({"id": "b", "name": "B", "backend": "claude"}),
            json!({"id": "g", "name": "G", "kind": "group", "members": ["a", "b"]}),
            json!({"id": "other", "name": "Other", "kind": "group", "members": ["a", "b"]}),
            json!({"id": "thread-task-a", "name": "Task", "backend": "claude", "threadOf": "a"}),
        ] {
            hub.store.save_bot(&serde_json::from_value(value).unwrap()).unwrap();
        }
        hub
    }

    fn save_activity_tasks(hub: &Hub) {
        hub.store.kv_set("work.a", &json!([
            {"id": "one", "title": "One", "brief": "work", "status": "working", "order": 0,
             "createdAt": 0, "startedAt": 20, "thread": "thread-task-a", "chat": {"group": {"id": "g", "name": "G"}}},
            {"id": "two", "title": "Two", "brief": "work", "status": "waiting", "order": 1,
             "createdAt": 1, "chat": {"group": {"id": "g", "name": "G"}}},
            {"id": "dm", "title": "Private", "brief": "work", "status": "working", "order": 2, "createdAt": 0},
            {"id": "elsewhere", "title": "Other", "brief": "work", "status": "working", "order": 3,
             "createdAt": 0, "chat": {"group": {"id": "other", "name": "Other"}}}
        ]).to_string()).unwrap();
    }

    #[tokio::test]
    async fn group_snapshot_keeps_all_owned_turns_and_tasks_and_ends_them_independently() {
        use crate::hub::BotStatus;
        use crate::store::Lane;
        let hub = activity_hub();
        save_activity_tasks(&hub);
        let a = crate::chat::group::chats::id("g", "a");
        let b = crate::chat::group::chats::id("g", "b");
        for (actor, turn, at) in [(&a, 11, 10), (&b, 12, 30)] {
            hub.set_runtime(actor, |r| {
                r.status = BotStatus::Working;
                r.lane = Some(Lane::main("g"));
                r.turn_id = Some(turn);
                r.started_at = Some(at);
            });
        }
        hub.set_runtime("a", |r| {
            r.status = BotStatus::Working;
            r.lane = Some(Lane::main("a"));
            r.activity = "PRIVATE".into();
        });
        let first = hub.bot_value_for_test("g");
        let activities = first["activities"].as_array().unwrap();
        assert_eq!(activities.len(), 4, "two turns and two tasks, with no DM/other-group leakage");
        assert_eq!(activities[0]["turnId"], 11);
        assert_eq!(activities[1]["taskId"], "one");
        assert_eq!(activities[2]["turnId"], 12);
        assert_eq!(activities[3]["status"], "queued");
        assert_eq!(first["startedAt"], activities[0]["startedAt"], "legacy fields use the same snapshot");
        let ids = activities.iter().map(|a| a["id"].clone()).collect::<Vec<_>>();
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), 4);
        assert!(activities.iter().all(|a| a["groupId"] == "g"));
        assert!(!first.to_string().contains("PRIVATE"));

        hub.set_runtime(&a, |r| *r = crate::hub::Runtime::default());
        let next = hub.bot_value_for_test("g");
        let remaining = next["activities"].as_array().unwrap();
        assert_eq!(remaining.iter().map(|a| a["id"].clone()).collect::<Vec<_>>(), ids[1..]);
        hub.store.kv_set("work.a", "[]").unwrap();
        hub.set_runtime(&b, |r| *r = crate::hub::Runtime::default());
        let empty = hub.bot_value_for_test("g");
        assert_eq!(empty["activities"], json!([]));
        assert_eq!(empty["status"], "idle");
        assert!(hub.bot_value_for_test("a").get("activities").is_none());
    }

    #[tokio::test]
    async fn group_snapshot_refreshes_only_the_group_that_owns_a_task_runtime_change() {
        let hub = activity_hub();
        save_activity_tasks(&hub);
        let mut events = hub.events.subscribe();
        hub.set_runtime("thread-task-a", |r| {
            r.status = crate::hub::BotStatus::NeedsYou;
            r.activity = "Approval".into();
        });
        let updates = std::iter::from_fn(|| events.try_recv().ok()).filter(|e| e["type"] == "bot").collect::<Vec<_>>();
        let group = updates.iter().find(|e| e["bot"]["id"] == "g").expect("owning group was refreshed");
        assert_eq!(group["bot"]["activities"][0]["status"], "needsYou");
        assert!(updates.iter().all(|e| e["bot"]["id"] != "other"));
        hub.set_runtime("a", |r| r.activity = "DM only".into());
        let own = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
        assert!(own.iter().all(|e| e["bot"]["id"] != "g" && e["bot"]["id"] != "other"));
    }

    #[tokio::test]
    async fn group_snapshot_replaces_a_turn_identity_when_only_the_execution_round_changes() {
        let hub = activity_hub();
        let actor = crate::chat::group::chats::id("g", "a");
        hub.set_runtime(&actor, |r| {
            r.status = crate::hub::BotStatus::Working;
            r.lane = Some(crate::store::Lane::main("g"));
            r.started_at = Some(10);
            r.turn_id = Some(1);
        });
        let first = hub.bot_value_for_test("g")["activities"][0]["id"].clone();
        let mut events = hub.events.subscribe();
        hub.set_runtime(&actor, |r| r.turn_id = Some(2));
        let updates = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
        let group = updates.iter().find(|e| e["bot"]["id"] == "g").unwrap();
        assert_ne!(first, group["bot"]["activities"][0]["id"]);
        assert_eq!(group["bot"]["activities"][0]["turnId"], 2);
    }

    #[tokio::test]
    async fn a_deleted_bot_leaves_its_groups_and_they_keep_their_latest_section() {
        let dir = std::env::temp_dir().join(format!("codync-groups-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let hub = Hub::new(store, "groups-test".into(), Identity::load_or_create(&dir).unwrap(), "test".into(), 0);
        for v in [
            json!({"id": "a", "name": "a", "backend": "claude", "cwd": "/tmp"}),
            json!({"id": "b", "name": "b", "backend": "claude", "cwd": "/tmp"}),
            json!({"id": "g", "name": "g", "kind": "group", "members": ["a", "b"], "section": "Work"}),
        ] {
            hub.store.save_bot(&serde_json::from_value::<BotConfig>(v).unwrap()).unwrap();
        }
        hub.rename_section("Work", Some("Play")).unwrap();
        hub.delete_bot("a").unwrap();
        let group = hub.store.bot("g").unwrap().unwrap().config;
        assert_eq!((group.members, group.section.as_deref()), (vec!["b".to_owned()], Some("Play")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
