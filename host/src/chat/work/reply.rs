//! A question the bot puts to a working thread with `tell_thread`'s `reply`, and its answer. The question goes in as
//! words passed on, marked as the bot asking ([`Passed::Asked`](super::tell::Passed)); the thread's next message
//! after it reached the thread's agent (`answered`, from its actor as the message ends) is the answer, not its report,
//! and goes back to the bot as a turn of its own in its chat (`Cmd::TaskAnswer`), as a report does. The bot's call
//! returns at once: nothing waits for the answer (talk between bots and threads is asynchronous: see "Talking
//! between bots and threads" in `docs/architecture/conversation-runtime.md`).
//! One question at a time a thread; one it never answers goes when its task ends or is set aside, or when it is taken
//! back before the thread heard it.

use super::prompts;
use super::tasks::Task;
use super::tell::Passed;
use super::thread::Refused;
use crate::LockExt;
use crate::agent::bot::Cmd;
use crate::analytics::{self, Event};
use crate::hub::Hub;
use crate::store::BotConfig;
use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

/// A question a thread was asked and hasn't answered yet (`Work::replies`, by thread).
pub(super) struct Pending {
    bot: String,
    // Pin the destination when asked: the thread may be reused before it replies.
    group: Option<String>,
    task: String,
    title: String,
    question: String,
    /// The task's hops: a task the bot adds in the turn the answer starts carries them on.
    hops: u8,
    /// It reached the thread's agent: the thread's next message is its answer.
    heard: bool,
}

/// How a question came out: `thread_replied`'s `outcome`.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum Outcome {
    /// Its answer started a turn in the bot's chat.
    Answered,
    /// The answer came but couldn't reach the bot's chat.
    Undelivered,
    /// Its task ended or was set aside first.
    Unanswered,
}

fn counted(hub: &Hub, outcome: Outcome) {
    let properties = json!({"outcome": outcome});
    analytics::capture(hub, Event::ThreadReplied, properties.as_object().cloned().unwrap_or_default());
}

/// `bot` asks `question` of `task`'s working thread `thread`: its next message once the question reached it is the
/// answer. Refused while it still owes the bot an answer.
pub(super) fn ask(hub: &Hub, bot: &str, task: &Task, thread: &str, question: &str) -> Result<()> {
    let mut replies = hub.work.replies.locked();
    if replies.contains_key(thread) {
        let why = format!(
            "\"{}\" hasn't answered your last question yet: its answer comes to you as a message of its own",
            task.title
        );
        return Err(Refused::error("busy", why));
    }
    let pending = Pending {
        bot: bot.to_owned(),
        group: task.chat.group().map(|group| group.id.clone()),
        task: task.id.clone(),
        title: task.title.clone(),
        question: question.to_owned(),
        hops: task.hops,
        heard: false,
    };
    replies.insert(thread.to_owned(), pending);
    Ok(())
}

/// The entries `entries` reached thread `cfg`'s agent (its turn began with them, or one joined it): a question of its
/// bot's among them makes its next message the answer.
pub fn heard(hub: &Hub, cfg: &BotConfig, entries: &[String]) {
    mark(hub, cfg, entries, true);
}

/// The question in `entry` didn't join the running turn after all: it waits for a turn of its own.
pub fn unheard(hub: &Hub, cfg: &BotConfig, entry: &str) {
    mark(hub, cfg, &[entry.to_owned()], false);
}

fn mark(hub: &Hub, cfg: &BotConfig, entries: &[String], heard: bool) {
    if !cfg.is_thread() || !hub.work.replies.locked().contains_key(&cfg.id) {
        return;
    }
    if entries.iter().any(|id| hub.store.entry(id).is_some_and(|e| Passed::of(&e.data) == Some(Passed::Asked)))
        && let Some(pending) = hub.work.replies.locked().get_mut(&cfg.id)
    {
        pending.heard = heard;
    }
}

/// Thread `cfg` wrote `text`, a message of its turn: when it answers its bot's question, the answer goes to the bot
/// as a turn of its own. Whether it did: then it isn't the turn's report.
pub fn answered(hub: &Hub, cfg: &BotConfig, text: &str) -> bool {
    let pending = {
        let mut replies = hub.work.replies.locked();
        if !replies.get(&cfg.id).is_some_and(|p| p.heard) {
            return false;
        }
        replies.remove(&cfg.id).expect("checked under this lock")
    };
    let prompt = prompts::answer(&pending.title, &pending.task, &pending.question, text.trim());
    let access = hub.ceilings.access(&cfg.id);
    let group = crate::chat::work::group_origin_for_task_thread(&hub.store, cfg);
    let sent = match group {
        Ok(current) if current != pending.group => Err(anyhow::anyhow!("task chat changed before reply")),
        Ok(Some(group)) => {
            crate::chat::group::speak::question_reply(hub, &group, &pending.bot, prompt, pending.hops, access)
        }
        Ok(None) => hub.send_cmd(&pending.bot, Cmd::TaskAnswer { prompt, hops: pending.hops, access, question: None }),
        Err(error) => Err(anyhow::anyhow!("group task scope unavailable: {error:#}")),
    };
    if let Err(error) = &sent {
        tracing::warn!(bot = pending.bot, error = format!("{error:#}"), "couldn't give a bot its thread's answer");
    }
    counted(hub, if sent.is_ok() { Outcome::Answered } else { Outcome::Undelivered });
    true
}

/// Thread `cfg`'s queued entry `data` was cancelled before it went out: when it is its bot's question, that goes.
pub fn withdrawn(hub: &Hub, cfg: &BotConfig, data: &Value) {
    if cfg.is_thread() && Passed::of(data) == Some(Passed::Asked) {
        forget(hub, &cfg.id);
    }
}

/// The question just registered for `thread` couldn't be posted: it goes, never asked.
pub(super) fn withdraw(hub: &Hub, thread: &str) {
    hub.work.replies.locked().remove(thread);
}

/// `thread`'s task ended or was set aside: a question it hadn't answered goes.
pub(super) fn forget(hub: &Hub, thread: &str) {
    if hub.work.replies.locked().remove(thread).is_some() {
        counted(hub, Outcome::Unanswered);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::calls::context::tests::{bot, hub};
    use crate::store::{EntryKind, Lane};

    fn asked(hub: &Hub, thread: &str) -> String {
        let task = Task::waiting("Docs", "x", None, None, 1);
        ask(hub, "b1", &task, thread, "how far?").expect("asked");
        let data = Passed::Asked.data("how far?");
        hub.add_entry(&Lane::main(thread), EntryKind::User, 1, &data).expect("posted").id
    }

    #[tokio::test]
    async fn group_exit_tell_thread_reply_uses_group_coordinator_or_cancels() {
        for group in [true, false] {
            let (hub, thread) = super::super::exit_task_fixture(group);
            let mut private = hub.attach_bot_for_test("exit-owner");
            let lane = Lane::main("exit-group");
            let epoch = hub.groups.start_test_epoch(&lane);
            let task = super::super::task_of(&hub.store, &thread).expect("working task");
            let ask_thread = || {
                ask(&hub, thread.owner(), &task, &thread.id, "Progress?").expect("asked");
                let entry = hub
                    .add_entry(&Lane::main(&thread.id), EntryKind::User, 1, &Passed::Asked.data("Progress?"))
                    .expect("question");
                heard(&hub, &thread, &[entry.id]);
            };
            ask_thread();
            assert!(answered(&hub, &thread, "Done"));
            assert!(hub.work.replies.locked().is_empty());
            if group {
                assert!(private.try_recv().is_err());
                let speak = hub.groups.take_speak_for_coordinator("exit-group", epoch).expect("group reply");
                assert!(matches!(speak.why, crate::chat::group::speak::Why::QuestionReply { .. }));
                let mut room = hub.store.bot("exit-group").expect("room").expect("room").config;
                room.members.clear();
                hub.store.save_bot(&room).expect("leave");
                ask_thread();
                assert!(answered(&hub, &thread, "Done again"));
                assert!(hub.work.replies.locked().is_empty());
                assert!(private.try_recv().is_err());
                assert!(hub.groups.take_speak_for_coordinator("exit-group", epoch).is_none());
            } else {
                assert!(matches!(private.try_recv().expect("private reply"), Cmd::TaskAnswer { .. }));
            }
        }
    }

    #[test]
    fn the_threads_next_message_after_the_question_is_the_answer_and_one_question_waits_at_a_time() {
        let hub = hub();
        let thread = BotConfig { thread_of: Some("b1".into()), ..bot("thread-1", "Mika", "/tmp") };
        hub.store.save_bot(&thread).expect("saved");
        let entry = asked(&hub, "thread-1");
        let task = Task::waiting("Docs", "x", None, None, 1);
        let busy = ask(&hub, "b1", &task, "thread-1", "and now?").expect_err("one at a time");
        assert_eq!(busy.downcast_ref::<Refused>().map(|r| r.category), Some("busy"));
        assert!(!answered(&hub, &thread, "still reading"), "before the question reached it");
        heard(&hub, &thread, std::slice::from_ref(&entry));
        unheard(&hub, &thread, &entry);
        assert!(!answered(&hub, &thread, "a steer it didn't take"));
        heard(&hub, &thread, &[entry]);
        assert!(answered(&hub, &thread, " Half done. "), "to the bot's chat, as a turn of its own");
        assert!(!answered(&hub, &thread, "the report"), "one message answers it");
        assert!(hub.work.replies.locked().is_empty());

        asked(&hub, "thread-1");
        forget(&hub, "thread-1");
        assert!(hub.work.replies.locked().is_empty(), "its task ended: the question goes");

        let entry = asked(&hub, "thread-1");
        let data = hub.store.entry(&entry).expect("posted").data;
        withdrawn(&hub, &thread, &Passed::Told.data("words"));
        assert!(!hub.work.replies.locked().is_empty(), "only the question goes with its entry");
        withdrawn(&hub, &thread, &data);
        assert!(ask(&hub, "b1", &task, "thread-1", "again?").is_ok(), "taken back unheard: it may be asked again");
    }
}
