//! Durable logical report addresses. A process/session id is never a routing fallback.
//!
//! Kept inside the box, not added to public task rows or prompts. Missing addresses on
//! old tasks are unverified: they cannot authorize delivery into a foreground chat.

use super::tasks::{Source, Task, TaskChat};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "camelCase")]
pub(super) enum Address {
    Foreground { bot: String },
    Group { bot: String, group: String },
    Task { task: String },
}

impl Address {
    pub(super) fn of(bot: &str, task: &Task) -> Self {
        if task.parent_request_id.is_some() || !task.source.is_bot() {
            Self::Task { task: task.id.clone() }
        } else {
            match &task.chat {
                TaskChat::Own => Self::Foreground { bot: bot.to_owned() },
                TaskChat::Group(group) => Self::Group { bot: bot.to_owned(), group: group.id.clone() },
            }
        }
    }
}

/// Bind new work once and forbid changes that would widen or redirect its visibility. A saved task whose address
/// is missing still cannot be bound now: only a task this box never held gets its address here, so a legacy row
/// keeps its unverified state ([`may_deliver`]).
pub(super) fn seal(bot: &str, before: &[Task], after: &mut [Task]) -> Result<()> {
    for task in after {
        let expected = Address::of(bot, task);
        if let Some(previous) = before.iter().find(|previous| previous.id == task.id) {
            ensure!(previous.address == task.address, "a task's logical address is immutable");
            ensure!(previous.chat.same_chat(&task.chat), "a task cannot move between private and group chats");
            if let Some(address) = &task.address {
                ensure!(*address == expected, "task scope does not match its logical address");
            }
        } else {
            ensure!(task.address.as_ref().is_none_or(|address| *address == expected), "invalid task scope");
            task.address = Some(expected);
        }
    }
    Ok(())
}

/// Authorize the actual report sink, not only admission. No implicit own-chat fallback.
pub(super) fn may_deliver(bot: &str, task: &Task) -> bool {
    task.address.as_ref() == Some(&Address::of(bot, task))
        && !(matches!(task.address, Some(Address::Task { .. }))
            && (task.chat.group().is_some() || (matches!(task.source, Source::Routine { .. }) && task.restarted)))
}

#[cfg(test)]
mod tests {
    use super::super::tasks::{self, FromGroup};
    use super::*;

    #[test]
    fn private_scope_cannot_be_promoted_to_a_room_or_another_bot() {
        let mut tasks = vec![Task::waiting("private", "secret", None, None, 0)];
        seal("b", &[], &mut tasks).unwrap();
        assert!(may_deliver("b", &tasks[0]));
        assert!(!may_deliver("other", &tasks[0]));
        let before = tasks.clone();
        tasks[0].chat = TaskChat::Group(FromGroup { id: "g".into(), name: "G".into() });
        assert!(seal("b", &before, &mut tasks).is_err());
        assert!(!may_deliver("b", &tasks[0]));
    }

    #[test]
    fn group_scope_has_no_private_fallback_and_legacy_is_unverified() {
        let mut task = Task::waiting("group", "x", None, None, 0);
        assert!(!may_deliver("b", &task));
        task.chat = TaskChat::Group(FromGroup { id: "g".into(), name: "G".into() });
        seal("b", &[], std::slice::from_mut(&mut task)).unwrap();
        assert!(may_deliver("b", &task));
        task.chat = TaskChat::Own;
        assert!(!may_deliver("b", &task));
    }

    #[test]
    fn foreground_gate_blocks_group_fallback_and_unknown_reports() {
        use crate::chat::calls::context::tests::{bot, hub};
        use crate::chat::work::{Report, may_report_to_foreground};
        let hub = hub();
        hub.store.save_bot(&bot("b", "B", "/tmp")).unwrap();
        let mut private = Task::waiting("private", "x", None, None, 0);
        let mut group = Task::waiting("group", "x", None, None, 0);
        group.chat = TaskChat::Group(FromGroup { id: "g".into(), name: "G".into() });
        let mut tasks = vec![private.clone(), group.clone()];
        seal("b", &[], &mut tasks).unwrap();
        private = tasks[0].clone();
        group = tasks[1].clone();
        hub.store.kv_set(&tasks::key("b"), &serde_json::to_string(&tasks).unwrap()).unwrap();
        let report = |task: &Task| Report {
            task: task.id.clone(),
            title: task.title.clone(),
            outcome: Ok("result".into()),
            round: 0,
            hops: 0,
            worktree: None,
            told: vec![],
            level: None,
        };
        assert!(may_report_to_foreground(&hub, "b", &report(&private)));
        assert!(!may_report_to_foreground(&hub, "b", &report(&group)));
        assert!(!may_report_to_foreground(&hub, "missing", &report(&private)));
        let mut stale = report(&private);
        stale.round = 1;
        assert!(!may_report_to_foreground(&hub, "b", &stale));
    }

    #[tokio::test]
    async fn group_report_may_only_be_persisted_to_its_own_group() {
        use crate::chat::calls::context::tests::{bot, hub};
        use crate::chat::group::speak;
        use crate::chat::work::{Report, may_report_to_foreground, may_report_to_group};
        let hub = hub();
        let member = bot("b", "Member", "/tmp");
        hub.store.save_bot(&member).unwrap();
        let group = crate::store::BotConfig {
            kind: crate::store::BotKind::Group,
            members: vec!["b".into()],
            ..bot("g", "Group", "/tmp")
        };
        hub.store.save_bot(&group).unwrap();
        let mut task = Task::waiting("t", "x", None, None, 0);
        task.chat = TaskChat::Group(FromGroup { id: "g".into(), name: "Group".into() });
        seal("b", &[], std::slice::from_mut(&mut task)).unwrap();
        task.report = Some(Report {
            task: task.id.clone(),
            title: task.title.clone(),
            outcome: Ok("result".into()),
            round: 0,
            hops: 0,
            worktree: None,
            told: vec![],
            level: None,
        });
        let report = task.report.clone().unwrap();
        tasks::change(&hub, "b", |tasks| {
            tasks.push(task.clone());
            Ok(())
        })
        .unwrap();

        let crew = FromGroup { id: "g".into(), name: "Group".into() };
        speak::report(&hub, "b", &crew, report.clone());
        assert!(hub.groups.reports_waiting("g", "b"), "the group queue receives the report");
        assert!(may_deliver("b", &tasks::load(&hub.store, "b")[0]), "valid report stays in its owning group");

        assert!(may_report_to_group(&hub, "b", "g", &report));
        assert!(!may_report_to_group(&hub, "b", "other", &report));
        assert!(!may_report_to_group(&hub, "other", "g", &report));
        let stale_round = Report { round: 1, ..report.clone() };
        assert!(!may_report_to_group(&hub, "b", "g", &stale_round));
        assert!(
            !may_report_to_foreground(&hub, "b", &stale_round),
            "a group report cannot cross into private foreground"
        );
    }

    #[test]
    fn background_scope_cannot_fall_back_to_foreground() {
        let mut task = Task::waiting("run", "x", None, None, 0);
        task.source = Source::Routine { id: "r".into(), run: "run".into() };
        seal("b", &[], std::slice::from_mut(&mut task)).unwrap();
        assert!(matches!(task.address, Some(Address::Task { .. })));
        assert!(may_deliver("b", &task), "source-specific routine delivery");
        task.restarted = true;
        assert!(!may_deliver("b", &task), "no foreground fallback after reopen");
        task.source = Source::Bot;
        assert!(!may_deliver("b", &task));
    }
}
