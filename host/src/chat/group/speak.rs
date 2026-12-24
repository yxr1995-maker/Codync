//! A member speaks up in a group by itself: the report of a task it started there (`chat::work::deliver`), or a
//! follow-up it set there (`routines::follow_up`), comes back to its chat there, as both come back to its own chat when
//! they started in that one.
//!
//! It is a room turn of its own ([`Rooms::speak`](super::Rooms)): right away when none runs, else once the running one
//! ends; reports that wait for the same member join one turn. A dropped or failed report whose owner group and member
//! still exist stays as a group task result, acknowledged only after its visible group line is durably stored. When its
//! group or member has gone, a group-scoped report stays unacknowledged for verification: it never enters the member's
//! private chat. A follow-up whose member left the group is cancelled. The member speaks first; who its words
//! @-mention answer in bounded rounds under the group's limits, and a blocked handoff says so in the room.
//! Two bots' conversation uses the same turns for what
//! wakes one of them there: a request the other side sent, the reply to one it sent from there, and a thread's question.
//! Nobody else is pulled in after them.

use super::{
    Answer, Asked, GroupMember, MAX_SAFETY_CEILING, Reply, TurnKind, ask_member, builtin_fallback_guard, cited,
    defer_explicit_mentions, entry_explicitly_targets_member, members,
};
use crate::agent::bot::Cmd;
use crate::analytics::{self, Event};
use crate::api::group_meta::stored as stored_meta;
use crate::chat::team::{self, BotReply};
use crate::chat::work::{self, FromGroup, Report};
use crate::hub::Hub;
use crate::remote::push::AlertSource;
use crate::store::{BotConfig, EntryKind, Lane, LimitKey};
use anyhow::Result;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

/// Why a member speaks up.
pub enum Why {
    /// Reports of tasks it started in the group.
    Reports(Vec<Report>),
    /// A follow-up it set in the group came due: its id.
    FollowUp(String),
    /// A request to it in a conversation: its id.
    Request(String),
    /// The reply to a request it sent from a conversation.
    Reply(Box<BotReply>),
    /// A thread it started in a conversation asks it something.
    Question { prompt: String, hops: u8, access: codync_network::Access, asked: work::ask_chat::Question },
    /// A thread from a group task answered a `tell_thread` question.
    QuestionReply { prompt: String, hops: u8, access: codync_network::Access },
    /// A bounded retry of a group @ turn that failed before its member could answer.
    IntakeRetry { prompt: String },
    /// A group @ turn that exhausted its retries: wake the room's admin to take over.
    IntakeEscalation { prompt: String },
}

impl Why {
    const REPORT: &str = "report";
}

/// A member waiting to speak up in a group.
pub struct Speak {
    pub member: String,
    pub why: Why,
}

impl Speak {
    /// `other` joins this one when both are reports of the same member's at the same level: `None`, else `other` back.
    pub(super) fn join(&mut self, other: Self) -> Option<Self> {
        let same_level = |a: &[Report], b: &[Report]| a.first().map(Report::access) == b.first().map(Report::access);
        match (&mut self.why, other) {
            (Why::Reports(reports), Self { member, why: Why::Reports(more) })
                if member == self.member && same_level(reports, &more) =>
            {
                reports.extend(more);
                None
            }
            (_, other) => Some(other),
        }
    }

    /// `group_spoke`'s `why`.
    const fn kind(&self) -> &'static str {
        match self.why {
            Why::Reports(_) => Why::REPORT,
            Why::FollowUp(_) => "followUp",
            Why::Request(_) => "request",
            Why::Reply(_) => "reply",
            Why::Question { .. } | Why::QuestionReply { .. } => "question",
            Why::IntakeRetry { .. } => "intakeRetry",
            Why::IntakeEscalation { .. } => "intakeEscalation",
        }
    }
}

/// How a member's speaking up went (`group_spoke`'s `outcome`).
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
enum Outcome {
    /// It said something to the room.
    Spoke,
    /// It passed, or ran past the room's wait.
    Silent,
    /// Its turn failed or never ran, or a follow-up's couldn't begin.
    Failed,
    /// The user's message or Stop dropped it before it began.
    Dropped,
    /// It left the group, or the group was deleted, before it began.
    Left,
}

/// `bot`'s task started in `group` ended with `report`: the bot tells the room ([`run`]), or the group receives a
/// durable task-result line when the turn is unavailable. A group-scoped report never falls back to the member's own chat.
pub fn report(hub: &Hub, bot: &str, group: &FromGroup, report: Report) {
    if !work::may_report_to_group(hub, bot, &group.id, &report) {
        return;
    }
    let speak = Speak { member: bot.to_owned(), why: Why::Reports(vec![report]) };
    if super::chats::member_of(hub, &group.id, bot) {
        place(hub, &group.id, speak);
    } else {
        fall_back(hub, &group.id, speak, Outcome::Left);
    }
}

/// `bot`'s follow-up `id`, set in `group`, is due: the bot's turn there. False when it left: cancel it.
pub fn follow_up(hub: &Hub, bot: &str, group: &str, id: String) -> bool {
    if !super::chats::member_of(hub, group, bot) {
        return false;
    }
    place(hub, group, Speak { member: bot.to_owned(), why: Why::FollowUp(id) });
    true
}

/// Wakes `bot` in conversation `group` for the request `id`.
pub fn request(hub: &Hub, group: &str, bot: &str, id: String) {
    place(hub, group, Speak { member: bot.to_owned(), why: Why::Request(id) });
}

/// `reply`, to a request `bot` sent from conversation `group`, reaches it there.
pub fn reply(hub: &Hub, group: &str, bot: &str, reply: BotReply) {
    place(hub, group, Speak { member: bot.to_owned(), why: Why::Reply(Box::new(reply)) });
}

/// A thread `bot` started in conversation `group` asks it `prompt`.
pub fn question(
    hub: &Hub,
    group: &str,
    bot: &str,
    prompt: String,
    hops: u8,
    access: codync_network::Access,
    asked: work::ask_chat::Question,
) {
    place(hub, group, Speak { member: bot.to_owned(), why: Why::Question { prompt, hops, access, asked } });
}

/// A `tell_thread` reply from a group task enters the same coordinator as `ask_chat`, never the private lane.
pub fn question_reply(
    hub: &Hub,
    group: &str,
    bot: &str,
    prompt: String,
    hops: u8,
    access: codync_network::Access,
) -> Result<()> {
    anyhow::ensure!(super::chats::member_of(hub, group, bot), "source group is unavailable");
    place(hub, group, Speak { member: bot.to_owned(), why: Why::QuestionReply { prompt, hops, access } });
    Ok(())
}

/// Wakes `member` for a bounded retry of a group @ turn that failed before it could answer.
pub(crate) fn retry_member(hub: &Hub, group: &str, member: &str, reason: &str, attempt: u32) {
    let prompt = format!(
        "A group @ turn you were asked to take failed before you could answer ({reason}). This is retry {attempt}. \
         Answer the user's request that is already in this group; use the group's context, do not move to a private chat."
    );
    place(hub, group, Speak { member: member.to_owned(), why: Why::IntakeRetry { prompt } });
}

/// Wakes the group's admin after a member's @ turn could not be recovered: a real turn, not just a notice.
pub(crate) fn escalate_admin(hub: &Hub, group: &str, admin: &str, member: &str, reason: &str, cooldowns: &str) {
    let prompt = format!(
        "The group @ turn for {member} could not be recovered ({reason}). Cooldown status: {cooldowns}. \
         Take over in this group: tell the user what failed and handle their request here. Do not bypass permissions \
         or move the conversation to a private chat."
    );
    place(hub, group, Speak { member: admin.to_owned(), why: Why::IntakeEscalation { prompt } });
}

/// Queues `speak` in `group`'s room, starting its coordinator when none runs.
fn place(hub: &Hub, group: &str, speak: Speak) {
    let lane = Lane::main(group);
    let Some(epoch) = hub.groups.speak(&lane, speak) else { return };
    if let Some(hub) = hub.me() {
        super::spawn_coordinator(&hub, group.to_owned(), lane, epoch);
    } else {
        // The host is going away: a report is redelivered at its next start.
        tracing::warn!(group, "a member's words in a group found no host to run them");
    }
}

/// What the user's message or Stop in `group` dropped before it began.
pub(crate) fn dropped(hub: &Hub, group: &str, speaks: Vec<Speak>) {
    for speak in speaks {
        fall_back(hub, group, speak, Outcome::Dropped);
    }
}

/// Group work never falls back to a private chat. Reports stay in the group, follow-ups and questions close;
/// only a bot-to-bot request reply retains its existing home-chat fallback.
fn fall_back(hub: &Hub, group: &str, speak: Speak, outcome: Outcome) {
    let home = matches!(speak.why, Why::Reply(_));
    captured(hub, speak.kind(), outcome, home, 0);
    match speak.why {
        Why::Reports(reports) => {
            // Its own filter: what no longer matches its task stays pending, wherever this goes.
            if super::chats::live(hub, group, &speak.member).is_some() {
                deliver_group_reports(hub, &speak.member, group, reports);
            } else {
                hand_home(hub, &speak.member, group, reports);
            }
        }
        Why::FollowUp(id) => hub.routines.drop_group_follow_up(hub, &id),
        // Dropped, it is cancelled.
        Why::Request(id) => drop(hub.team.take(&id)),
        Why::Reply(reply) => home_cmd(hub, &speak.member, Cmd::BotReply(*reply)),
        Why::Question { asked, .. } => {
            if let Some(hub) = hub.me() {
                work::ask_chat::unheard(&hub, &asked);
            } else {
                work::ask_chat::forget(hub, asked.thread());
            }
        }
        Why::QuestionReply { .. } | Why::IntakeRetry { .. } | Why::IntakeEscalation { .. } => {}
    }
}

fn home_cmd(hub: &Hub, bot: &str, cmd: Cmd) {
    if let Err(error) = hub.send_cmd(bot, cmd) {
        tracing::warn!(bot, error = format!("{error:#}"), "couldn't hand something back to a bot's chat");
    }
}

/// `reports` stay bound to their owning group. If the group or member has gone, keep the outbox unacknowledged for
/// verification; a report bound to a group never enters the member's private foreground chat.
fn hand_home(hub: &Hub, bot: &str, group: &str, reports: Vec<Report>) {
    if reports.is_empty() {
        return;
    }
    if super::chats::live(hub, group, bot).is_some() {
        deliver_group_reports(hub, bot, group, reports);
        return;
    }
    for report in reports {
        if !work::may_report_to_group(hub, bot, group, &report) {
            continue;
        }
        team::conversation::work_over(hub, bot, group, &report.outcome, report.access());
    }
}

fn deliver_group_reports(hub: &Hub, bot: &str, group: &str, reports: Vec<Report>) {
    let Some(from) = super::chats::live(hub, group, bot) else { return };
    for report in reports {
        if !work::may_report_to_group(hub, bot, group, &report) {
            continue;
        }
        let outcome = report.outcome.clone();
        let access = report.access();
        let delivered = super::work::ended_report(
            hub,
            bot,
            &from,
            &report,
            if outcome.is_ok() { super::work::Line::Done } else { super::work::Line::Failed },
        );
        if delivered {
            work::reported(hub, bot, std::slice::from_ref(&report));
        }
        team::conversation::work_over(hub, bot, group, &outcome, access);
    }
}

fn captured(hub: &Hub, why: &str, outcome: Outcome, fell_back: bool, asked: usize) {
    let properties = json!({"why": why, "outcome": outcome, "fellBack": fell_back, "asked": asked});
    analytics::capture(hub, Event::GroupSpoke, properties.as_object().cloned().unwrap_or_default());
}

/// What the member is asked to speak up about; `None` for a follow-up or request cancelled meanwhile.
fn asked(hub: &Hub, speak: &Speak) -> Result<Option<Asked>> {
    Ok(match &speak.why {
        Why::Reports(reports) => {
            let hops = reports.iter().map(|r| r.hops).max().unwrap_or(0);
            let access =
                reports.iter().fold(codync_network::Access::Allow, |acc, r| crate::access::stricter(acc, r.access()));
            let came: Vec<&str> =
                reports.iter().map(|r| r.outcome.as_ref().unwrap_or_else(|why| why).as_str()).collect();
            let mut asked = Asked::of(TurnKind::Report, Some(work::report_prompt(reports)), hops);
            asked.access = access;
            asked.fallback = Some(came.join("\n\n")).filter(|text| !text.is_empty());
            Some(asked)
        }
        Why::FollowUp(id) => hub.routines.begin_follow_up(hub, &speak.member, id)?.map(Asked::follow_up),
        // A host going down starts none: it stays queued, and the next start sends it again.
        Why::Request(id) => {
            (!hub.routines.stopping()).then(|| hub.team.begin(id)).flatten().map(|(prompt, access, hops)| {
                let mut asked = Asked::of(TurnKind::Request, Some(prompt), hops);
                asked.access = access;
                asked.request = Some(id.clone());
                asked
            })
        }
        Why::Reply(reply) => {
            let prompt = team::reply_prompt(std::slice::from_ref(&**reply), reply.access());
            let mut asked = Asked::of(TurnKind::Reply, Some(prompt), reply.hops());
            asked.access = reply.access();
            asked.delivers = reply.entry().map(str::to_owned);
            Some(asked)
        }
        Why::Question { prompt, hops, access, .. } => {
            let mut asked = Asked::of(TurnKind::Question, Some(prompt.clone()), *hops);
            asked.access = *access;
            Some(asked)
        }
        Why::QuestionReply { prompt, hops, access } => {
            let mut asked = Asked::of(TurnKind::QuestionReply, Some(prompt.clone()), *hops);
            asked.access = *access;
            Some(asked)
        }
        Why::IntakeRetry { prompt } | Why::IntakeEscalation { prompt } => {
            Some(Asked::of(TurnKind::Room, Some(prompt.clone()), 0))
        }
    })
}

/// Runs `speak`'s room turn in `lane` (epoch `epoch`): the member speaks, then who it @-mentioned relay in bounded rounds.
pub(super) async fn run(
    hub: &Arc<Hub>,
    group_id: &str,
    lane: &Lane,
    epoch: u64,
    mut speak: Speak,
    asked: &mut HashMap<String, i64>,
) -> Result<()> {
    let group = match super::group(hub, group_id) {
        Ok(group) => group,
        Err(error) => {
            fall_back(hub, group_id, speak, Outcome::Left);
            return Err(error);
        }
    };
    if let Why::Reports(reports) = &mut speak.why {
        reports.retain(|report| work::may_report_to_group(hub, &speak.member, group_id, report));
        if reports.is_empty() {
            return Ok(());
        }
    }
    let Some(member) = members(hub, &group).into_iter().find(|m| m.id == speak.member) else {
        fall_back(hub, group_id, speak, Outcome::Left);
        return Ok(());
    };
    let what = match self::asked(hub, &speak) {
        Ok(Some(what)) => what,
        Ok(None) => return Ok(()),
        Err(error) => {
            captured(hub, speak.kind(), Outcome::Failed, false, 0);
            return Err(error);
        }
    };
    let follow_up = what.kind == TurnKind::FollowUp;
    let access = what.access;
    let since = hub.store.messages_after(lane, 0, 1)?.last().map_or(0, |e| e.seq);
    let answer = ask_member(hub, &group, lane, epoch, &member, what, asked, None, None, None, None).await;
    if follow_up {
        hub.routines.end_follow_up(&member.id);
    }
    let outcome = match &answer {
        Ok(Answer::Spoke(_)) => Outcome::Spoke,
        Ok(Answer::Silent | Answer::Overdue | Answer::Tripped) => Outcome::Silent,
        Ok(Answer::Unheard) | Err(_) => Outcome::Failed,
    };
    let kind = speak.kind();
    match speak.why {
        // The turn's end settled it (`conversation::turn_ended`), unless it never got to run.
        Why::Request(id) if outcome == Outcome::Failed && !hub.routines.stopping() => {
            if let Some(request) = hub.team.take(&id) {
                request.fail(&team::no_reply::not_started("it couldn't answer"));
            }
        }
        Why::Reply(reply) if outcome == Outcome::Failed => home_cmd(hub, &member.id, Cmd::BotReply(*reply)),
        Why::Question { asked, .. } if outcome == Outcome::Failed => work::ask_chat::unheard(hub, &asked),
        Why::Reports(reports) => match &answer {
            Ok(Answer::Spoke(_)) => {
                let delivered: Vec<_> = reports
                    .iter()
                    .filter(|report| work::may_report_to_group(hub, &member.id, group_id, report))
                    .cloned()
                    .collect();
                if !delivered.is_empty() {
                    work::reported(hub, &member.id, &delivered);
                }
            }
            // No visible answer yet: persist a result line before acknowledging the outbox.
            _ => hand_home(hub, &member.id, group_id, reports),
        },
        // A reply is marked delivered by the member, when its turn starts: the room may stop waiting first.
        Why::Request(_)
        | Why::Reply(_)
        | Why::Question { .. }
        | Why::QuestionReply { .. }
        | Why::IntakeRetry { .. }
        | Why::IntakeEscalation { .. }
        | Why::FollowUp(_) => {}
    }
    // A conversation's two sides don't pull each other in, and only the user's own messages there alert.
    if group.conversation.is_some() {
        captured(hub, kind, outcome, false, 0);
        return answer.map(drop);
    }
    let Ok(Answer::Spoke(text)) = answer else {
        let fell_back = outcome == Outcome::Failed && kind == Why::REPORT;
        captured(hub, kind, outcome, fell_back, 0);
        return answer.map(drop);
    };
    let (named, last) = answer_mentions(hub, &group, lane, epoch, since, access, asked).await?;
    captured(hub, kind, outcome, false, named);
    let source = if kind == Why::REPORT { AlertSource::Report } else { AlertSource::Unprompted };
    last.unwrap_or_else(|| Reply::of(&member, text)).alert(hub, group_id, source)
}

/// Explicit @-mentions in a member's words relay in bounded rounds: the group's `groupRounds` / `groupReplies`
/// limits and `MAX_SAFETY_CEILING` apply, as does the builtin loop guard. Any blocked handoff is announced
/// in the room and logged with its targets and reason. How many were asked, and the last reply.
async fn answer_mentions(
    hub: &Arc<Hub>,
    group: &BotConfig,
    lane: &Lane,
    epoch: u64,
    mut since: i64,
    access: codync_network::Access,
    asked: &mut HashMap<String, i64>,
) -> Result<(usize, Option<Reply>)> {
    let members = members(hub, group);
    let (max_rounds, max_replies) =
        (group.limits.count(LimitKey::GroupRounds), group.limits.count(LimitKey::GroupReplies));
    let turn_start = since;
    let (mut asked_count, mut replies, mut last) = (0, 1, None);
    for round in 1..=MAX_SAFETY_CEILING {
        if !hub.groups.current(lane, epoch) {
            break;
        }
        let said: Vec<_> = hub
            .store
            .messages_after(lane, since, super::HISTORY_LINES)?
            .into_iter()
            .filter(|e| e.kind == EntryKind::Agent.as_str())
            .collect();
        let named: Vec<GroupMember> = cited(&members, &said, asked).into_iter().cloned().collect();
        if named.is_empty() {
            break;
        }
        let named_ids: Vec<String> = named.iter().map(|m| m.id.clone()).collect();
        if stored_meta(hub, &group.id).chat_paused {
            defer_explicit_mentions(hub, &group.id, lane, &named_ids, "chatPaused");
            break;
        }
        if max_rounds.is_some_and(|max| round >= max) {
            defer_explicit_mentions(hub, &group.id, lane, &named_ids, "groupRounds limit reached");
            break;
        }
        since = said.iter().map(|e| e.seq).max().unwrap_or(since);
        let since_user: Vec<_> = hub
            .store
            .messages_after(lane, turn_start, super::HISTORY_LINES)?
            .into_iter()
            .filter(super::is_active_group_entry)
            .collect();
        if let Some(reason) = builtin_fallback_guard(hub, lane, &members, &since_user, None) {
            let targets: Vec<String> = named.iter().map(|m| m.id.clone()).collect();
            defer_explicit_mentions(hub, &group.id, lane, &targets, &reason);
            break;
        }
        if replies >= MAX_SAFETY_CEILING {
            defer_explicit_mentions(hub, &group.id, lane, &named_ids, "safety ceiling reached");
            break;
        }
        if max_replies.is_some_and(|max| replies >= max) {
            defer_explicit_mentions(hub, &group.id, lane, &named_ids, "groupReplies limit reached");
            break;
        }
        for (index, member) in named.iter().enumerate() {
            if !hub.groups.current(lane, epoch) {
                break;
            }
            if stored_meta(hub, &group.id).chat_paused {
                defer_explicit_mentions(hub, &group.id, lane, &named_ids[index..], "chatPaused");
                break;
            }
            if replies >= MAX_SAFETY_CEILING {
                defer_explicit_mentions(hub, &group.id, lane, &named_ids[index..], "safety ceiling reached");
                break;
            }
            if max_replies.is_some_and(|max| replies >= max) {
                defer_explicit_mentions(hub, &group.id, lane, &named_ids[index..], "groupReplies limit reached");
                break;
            }
            let trigger = said.iter().rev().find(|e| entry_explicitly_targets_member(e, member)).map(|e| e.id.as_str());
            let mut mentioned = Asked::mentioned();
            mentioned.access = access;
            asked_count += 1;
            match ask_member(hub, group, lane, epoch, member, mentioned, asked, None, trigger, None, None).await? {
                Answer::Spoke(text) => {
                    replies += 1;
                    last = Some(Reply::of(member, text));
                }
                Answer::Tripped => {
                    defer_explicit_mentions(hub, &group.id, lane, &named_ids[index..], "group turn fused");
                    return Ok((asked_count, last));
                }
                Answer::Overdue | Answer::Unheard => {
                    defer_explicit_mentions(
                        hub,
                        &group.id,
                        lane,
                        &named_ids[index..=index],
                        "member unavailable or overdue",
                    );
                }
                Answer::Silent => {}
            }
        }
    }
    Ok((asked_count, last))
}
