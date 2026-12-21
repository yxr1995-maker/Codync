//! Read-only summaries of tasks started in a group chat.

use super::{Status, Task, tasks};
use crate::hub::{ActivityStatus, Hub};

/// One task attributed to a specific group, independent of the member's own chat or other groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupTaskActivity {
    /// The task id is unique within the member's work box and identifies this activity.
    pub task_id: String,
    pub bot_id: String,
    pub group_id: String,
    /// `Working`, `Queued` or `NeedsYou`, derived from the task and its thread runtime.
    pub status: ActivityStatus,
    pub title: String,
    pub activity: String,
    pub started_at: Option<i64>,
}

/// The owning group of the task this exact thread currently works on; never infer it from membership.
pub fn group_for_task_thread(store: &crate::store::Store, thread: &str) -> Option<String> {
    let row = store.bot(thread).ok().flatten().filter(|row| !row.deleted)?;
    if row.config.is_group_chat() {
        return None;
    }
    let tasks = tasks::load(store, row.config.thread_of.as_deref()?);
    tasks::of_thread(&tasks, thread)?.chat.group().map(|group| group.id.clone())
}

/// Every queued or working task in `member_id`'s box that reports back to exactly `group_id`.
pub fn group_task_activities(hub: &Hub, member_id: &str, group_id: &str) -> Vec<GroupTaskActivity> {
    let mut activities = tasks::load(&hub.store, member_id)
        .into_iter()
        .filter(|task| {
            matches!(task.status, Status::Working | Status::Waiting)
                && task.chat.group().is_some_and(|group| group.id == group_id)
        })
        .map(|task| activity(hub, member_id, group_id, task))
        .collect::<Vec<_>>();
    activities.sort_by(|left, right| {
        match (left.started_at, right.started_at) {
            (Some(left_at), Some(right_at)) => left_at.cmp(&right_at),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| left.task_id.cmp(&right.task_id))
    });
    activities
}

fn activity(hub: &Hub, member_id: &str, group_id: &str, task: Task) -> GroupTaskActivity {
    let runtime =
        (task.status == Status::Working).then(|| task.thread.as_deref().map(|thread| hub.runtime(thread))).flatten();
    let status = if task.status == Status::Waiting {
        ActivityStatus::Queued
    } else if runtime.as_ref().is_some_and(|runtime| runtime.status == crate::hub::BotStatus::NeedsYou) {
        ActivityStatus::NeedsYou
    } else {
        ActivityStatus::Working
    };
    let activity = runtime.map_or_else(String::new, |runtime| runtime.activity);
    GroupTaskActivity {
        task_id: task.id,
        bot_id: member_id.to_owned(),
        group_id: group_id.to_owned(),
        status,
        title: task.title,
        activity,
        started_at: task.started_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::calls::context::tests::{bot, hub as test_hub};
    use crate::hub::BotStatus;
    use crate::store::BotConfig;
    use serde_json::json;

    fn task(id: &str, status: &str, group: Option<&str>, title: &str, started_at: Option<i64>) -> serde_json::Value {
        let mut task = json!({
            "id": id,
            "title": title,
            "brief": "work",
            "status": status,
            "order": 0,
            "createdAt": 0,
        });
        if let Some(group) = group {
            task["chat"] = json!({"group": {"id": group, "name": group}});
        }
        if let Some(started_at) = started_at {
            task["startedAt"] = json!(started_at);
        }
        task
    }

    fn save_tasks(hub: &Hub, member: &str, tasks: &[serde_json::Value]) {
        hub.store
            .kv_set(&format!("{}{}", tasks::PREFIX, member), &serde_json::to_string(tasks).expect("tasks serialize"))
            .expect("tasks saved");
    }

    #[test]
    fn group_task_activity_is_scoped_to_the_exact_group_and_excludes_own_tasks() {
        let hub = test_hub();
        let member = bot("member", "Member", "/tmp");
        let other = bot("other", "Other", "/tmp");
        hub.store.save_bot(&member).expect("member saved");
        hub.store.save_bot(&other).expect("other saved");
        save_tasks(
            &hub,
            &member.id,
            &[
                task("in-a", "waiting", Some("group-a"), "A", None),
                task("in-b", "working", Some("group-b"), "B", Some(2)),
                task("own", "working", None, "Own", Some(1)),
            ],
        );
        save_tasks(&hub, &other.id, &[task("other-member", "working", Some("group-a"), "Other", Some(3))]);

        let summaries = group_task_activities(&hub, &member.id, "group-a");
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].task_id, "in-a");
        assert_eq!(summaries[0].bot_id, member.id);
        assert_eq!(summaries[0].group_id, "group-a");
        assert_eq!(summaries[0].status, ActivityStatus::Queued);
    }

    #[test]
    fn group_task_activity_distinguishes_queued_working_and_needs_you() {
        let hub = test_hub();
        let member = bot("member", "Member", "/tmp");
        hub.store.save_bot(&member).expect("member saved");
        let working = BotConfig { id: "thread-working".into(), thread_of: Some(member.id.clone()), ..member.clone() };
        let needs_you =
            BotConfig { id: "thread-needs-you".into(), thread_of: Some(member.id.clone()), ..member.clone() };
        hub.store.save_bot(&working).expect("working thread saved");
        hub.store.save_bot(&needs_you).expect("needs-you thread saved");
        hub.set_runtime(&working.id, |runtime| {
            runtime.status = BotStatus::Working;
            runtime.activity = "Implementing".into();
        });
        hub.set_runtime(&needs_you.id, |runtime| runtime.status = BotStatus::NeedsYou);
        save_tasks(
            &hub,
            &member.id,
            &[
                task("queued", "waiting", Some("group-a"), "Queued", None),
                {
                    let mut value = task("working", "working", Some("group-a"), "Working", Some(10));
                    value["thread"] = json!(working.id);
                    value
                },
                {
                    let mut value = task("needs-you", "working", Some("group-a"), "Needs you", Some(11));
                    value["thread"] = json!(needs_you.id);
                    value
                },
            ],
        );

        let summaries = group_task_activities(&hub, &member.id, "group-a");
        assert_eq!(
            summaries.iter().map(|summary| summary.task_id.as_str()).collect::<Vec<_>>(),
            ["working", "needs-you", "queued"]
        );
        assert_eq!(summaries[0].status, ActivityStatus::Working);
        assert_eq!(summaries[0].activity, "Implementing");
        assert_eq!(summaries[1].status, ActivityStatus::NeedsYou);
        assert_eq!(summaries[2].status, ActivityStatus::Queued);
    }

    #[test]
    fn group_task_activity_lists_all_concurrent_tasks_in_stable_order() {
        let hub = test_hub();
        let member = bot("member", "Member", "/tmp");
        hub.store.save_bot(&member).expect("member saved");
        save_tasks(
            &hub,
            &member.id,
            &[
                task("later", "working", Some("group-a"), "Later", Some(20)),
                task("none-b", "waiting", Some("group-a"), "No start B", None),
                task("earlier", "working", Some("group-a"), "Earlier", Some(10)),
                task("none-a", "waiting", Some("group-a"), "No start A", None),
            ],
        );

        let summaries = group_task_activities(&hub, &member.id, "group-a");
        assert_eq!(
            summaries.iter().map(|summary| summary.task_id.as_str()).collect::<Vec<_>>(),
            ["earlier", "later", "none-a", "none-b"]
        );
    }
}
