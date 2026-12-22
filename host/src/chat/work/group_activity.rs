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

/// Resolve the current task before completed/archived work, including a private continuation of a group thread.
/// Unlike activity summaries this is an authorization input: unreadable metadata must not become private scope.
pub(crate) fn group_origin_for_task_thread(
    store: &crate::store::Store,
    cfg: &crate::store::BotConfig,
) -> anyhow::Result<Option<String>> {
    let Some(owner) = cfg.thread_of.as_deref().filter(|_| cfg.in_box()) else { return Ok(None) };
    let tasks: Vec<Task> =
        store.kv_read(&tasks::key(owner))?.map(|raw| serde_json::from_str(&raw)).transpose()?.unwrap_or_default();
    let latest = tasks
        .iter()
        .filter(|task| task.thread.as_deref() == Some(&cfg.id))
        .max_by_key(|task| (task.status == Status::Working, task.started_at, task.ended_at, task.order));
    if let Some(task) = latest {
        return task_group_origin(owner, task);
    }
    if let Some(raw) = store.archived_by_thread(owner, &cfg.id)?.first() {
        return task_group_origin(owner, &serde_json::from_str(raw)?);
    }
    // The creation marker retains scope even if the task record was removed. Normal continuations keep their
    // immutable TaskChat/Address through completion, parking and reopening and therefore take precedence above.
    Ok(cfg.group_origin.clone())
}

fn task_group_origin(owner: &str, task: &Task) -> anyhow::Result<Option<String>> {
    if let Some(address) = &task.address {
        anyhow::ensure!(
            *address == super::scope::Address::of(owner, task),
            "task scope does not match its logical address"
        );
    }
    Ok(task.chat.group().map(|group| group.id.clone()))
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
    fn task_thread_origin_tracks_current_task_and_last_archived_task() {
        let hub = test_hub();
        let member = bot("member", "Member", "/tmp");
        let thread = BotConfig {
            id: "thread-origin".into(),
            thread_of: Some(member.id.clone()),
            group_origin: Some("group-old".into()),
            ..member.clone()
        };
        hub.store.save_bot(&member).expect("member saved");
        hub.store.save_bot(&thread).expect("thread saved");

        let mut active = Task::waiting("active", "work", None, None, 1);
        active.status = Status::Working;
        active.thread = Some(thread.id.clone());
        active.chat = tasks::TaskChat::Group(super::super::FromGroup { id: "group-new".into(), name: "New".into() });
        super::super::scope::seal(&member.id, &[], std::slice::from_mut(&mut active)).unwrap();
        save_tasks(&hub, &member.id, &[serde_json::to_value(&active).unwrap()]);
        assert_eq!(group_origin_for_task_thread(&hub.store, &thread).unwrap().as_deref(), Some("group-new"));

        let archived = Task { status: Status::Done, ended_at: Some(5), ..active.clone() };
        hub.store
            .archive_tasks(
                &member.id,
                &[(archived.id.clone(), archived.thread.clone(), 5, serde_json::to_string(&archived).unwrap())],
            )
            .unwrap();
        save_tasks(&hub, &member.id, &[]);
        assert_eq!(group_origin_for_task_thread(&hub.store, &thread).unwrap().as_deref(), Some("group-new"));
        hub.store.park_thread(&thread).unwrap();
        let parked = hub.store.parked_thread(&thread.id).unwrap().unwrap();
        assert_eq!(group_origin_for_task_thread(&hub.store, &parked).unwrap().as_deref(), Some("group-new"));
        hub.store.unpark_thread(&thread.id).unwrap();

        let mut own = Task {
            id: "private-next".into(),
            chat: tasks::TaskChat::Own,
            address: None,
            started_at: Some(6),
            ..active
        };
        super::super::scope::seal(&member.id, &[], std::slice::from_mut(&mut own)).unwrap();
        save_tasks(&hub, &member.id, &[serde_json::to_value(&own).unwrap()]);
        assert_eq!(
            group_origin_for_task_thread(&hub.store, &thread).unwrap(),
            None,
            "a current private task overrides the creation marker"
        );
        own.status = Status::Done;
        own.ended_at = Some(7);
        save_tasks(&hub, &member.id, &[serde_json::to_value(&own).unwrap()]);
        assert_eq!(
            group_origin_for_task_thread(&hub.store, &thread).unwrap(),
            None,
            "completion preserves private scope"
        );
        hub.store
            .archive_tasks(&member.id, &[(own.id.clone(), own.thread.clone(), 7, serde_json::to_string(&own).unwrap())])
            .unwrap();
        save_tasks(&hub, &member.id, &[]);
        hub.store.park_thread(&thread).unwrap();
        assert_eq!(
            group_origin_for_task_thread(&hub.store, &thread).unwrap(),
            None,
            "archived private continuation overrides an older group"
        );
        hub.store.unpark_thread(&thread.id).unwrap();
        own.status = Status::Working;
        save_tasks(&hub, &member.id, &[serde_json::to_value(&own).unwrap()]);
        assert_eq!(group_origin_for_task_thread(&hub.store, &thread).unwrap(), None, "reopening keeps its scope");

        own.chat = tasks::TaskChat::Group(super::super::FromGroup { id: "other".into(), name: String::new() });
        save_tasks(&hub, &member.id, &[serde_json::to_value(&own).unwrap()]);
        assert!(
            group_origin_for_task_thread(&hub.store, &thread).is_err(),
            "inconsistent logical address fails closed"
        );
        hub.store.kv_set(&tasks::key(&member.id), "invalid").unwrap();
        assert!(
            group_origin_for_task_thread(&hub.store, &thread).is_err(),
            "unreadable box never authorizes private routing"
        );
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
