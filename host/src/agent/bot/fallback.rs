//! The bot's side of its fallback chain (`agent::fallback`). Each turn starts on the first agent, in order, that
//! isn't resting; when the agent fails for a reason that moves on, the same turn starts again on the next one, told
//! what the agents before it did. Each agent keeps its own session (`park`), so going back resumes it, with a
//! catch-up of what was said meanwhile.

mod handoff;
mod model;
mod park;
mod resend;
mod tried;

pub(crate) use handoff::carries_session;
pub(crate) use handoff::{owe_move, owe_switch};
pub(super) use park::resume_step;
pub(crate) use park::{kept_step, kept_step_exact, leave_fallback, on_fallback};

use super::held::Held;
use super::{Actor, Done, NoticeStyle};
use crate::LockExt;
use crate::agent::fallback::carry::Change;
use crate::agent::fallback::{self, Reason, carry, rest};
use crate::agent::login_profiles::Login;
use crate::analytics::Carried;
use crate::prompt::{self, NoteKind};
use crate::store::{BotConfig, Entry, EntryKind, Lane, Store, now_ms};
use codync_agent::models_chain::Family;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// What a chat line carries of a handoff for the apps to unfold, in bytes (`carry::excerpt`).
const LINE_CARRIED: usize = 8_000;
/// Chat messages read for a recap or a catch-up.
const READ: i64 = 120;
/// What the next agent hears when the one before failed in a turn it began by itself.
const OWN_TURN_NOTE: &str = "The work run in the background ended, and the agent before you stopped while answering it. Check what it left and finish the task; your last message is the report.";

/// The context window the agent on `login` last reported in `bot`'s own chat, in tokens (`note_agent_window`).
/// Deleted with the bot's other `fallback.` records.
fn agent_window_key(bot: &str, login: &str) -> String {
    format!("fallback.window.{bot}.{login}")
}

fn window(store: &Store, bot: &str, login: &str) -> Option<u64> {
    store.kv_get(&agent_window_key(bot, login)).and_then(|v| v.parse().ok())
}

/// The context window the bot's own agent (its own login, not a fallback's) last reported in its own chat.
pub(crate) fn context_window(store: &Store, cfg: &BotConfig) -> Option<u64> {
    window(store, &cfg.id, &fallback::login::of(cfg))
}

/// Records [`context_window`] as if the bot's own agent had reported it.
#[cfg(test)]
pub(crate) fn set_context_window(store: &Store, cfg: &BotConfig, size: u64) {
    store.kv_set(&agent_window_key(&cfg.id, &fallback::login::of(cfg)), &size.to_string()).expect("a test store");
}

/// What a turn needs to start again on the next agent.
#[derive(Clone)]
struct Attempt {
    lane: Lane,
    entries: Vec<String>,
    text: String,
}

/// The running turn's place in the chain.
#[derive(Default)]
pub(super) struct Relay {
    /// The turn, to start again elsewhere; `None` for a hidden turn (a compaction, a resume).
    attempt: Option<Attempt>,
    /// Agents this turn already failed on: their login (`login::of`), or a step on it (`fallback::step_key`) when the
    /// failure was its model's alone (`model_scoped`).
    tried: Vec<String>,
    /// Agents that can't run their step as set up (no such model: that step, `fallback::step_key`; no such mode: the
    /// login): skipped, and the turn moves on, without resting them.
    skipped: Vec<String>,
    /// Agents this turn left signed out, in order, whose sign-in cards are in the chat. When no agent can answer, the
    /// first one's card holds the turn's messages.
    signed_out: Vec<Login>,
    /// The next `start_turn` is this turn again, on the next agent.
    retrying: bool,
    /// The agents that failed this turn, in order: why, and what each had done.
    failed: Vec<carry::Failed>,
    /// Why the agent just left stopped and when it comes back, for the chat line.
    stopped: Option<(Reason, Option<i64>)>,
    /// Every agent of the chain failed this turn: its failure notice says how each one is.
    exhausted: bool,
    /// The attempt failed while the computer was offline: the chain stays, and the turn waits for the network.
    offline: bool,
    /// The agent the turn moved down to needs a sign-in while one above it comes back by time alone: the turn goes
    /// back to the top then (`resend_at`), its sign-in card holding nothing.
    back_to_top: bool,
    /// The main session moved off this agent (and its session): its next turn there starts with a recap or a
    /// catch-up. Kept until the main session comes up on an agent.
    recap: Option<(String, Option<String>)>,
    /// The turn's move down the chain, told in the chat once the agent it moved to is up (`tell_moved`): a start that
    /// fails moves on again or reports the failure, and no line says an agent carried on that never started (#783). A
    /// move a failed start left untold goes on to the next turn.
    moved: Option<Moved>,
    /// This attempt's move in the chat, which shows what the agent was told once its session is up.
    line: Option<String>,
    /// This attempt carries in the user's switch (`handoff`): its line stops being pending once the prompt is out.
    pub(super) handing_off: bool,
    /// What this attempt's agent hears first after the user's handoff (`carry_in`); this turn's only.
    pub(super) carried: Option<String>,
    /// The turn's messages, held for a sign-in or sent again: a thread's task goes on past the turn (`task_goes_on`).
    pub(super) held: Option<Held>,
}

/// Whether what `carry_in` carried already tells the agent the chat's earlier messages: a thread then doesn't tell
/// them again through `work::picked_up` or `work::went_on`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum History {
    Carried,
    Untold,
}

/// A move of the turn not yet in the chat: the agent it left, why that one stopped, and the step it is on now.
struct Moved {
    from: BotConfig,
    stopped: Option<(Reason, Option<i64>)>,
    target: usize,
}

impl Relay {
    /// What this attempt alone knew is forgotten: a new attempt, or a hidden turn, starts.
    fn new_attempt(&mut self) {
        self.exhausted = false;
        self.offline = false;
        self.back_to_top = false;
        self.carried = None;
        self.handing_off = false;
    }

    /// The attempt failed while the computer was offline (`went_offline`).
    pub(super) fn offline(&self) -> bool {
        self.offline
    }

    /// This attempt is a fallback retry of a turn that already failed on an earlier agent.
    pub(super) fn retrying_turn(&self) -> bool {
        !self.failed.is_empty()
    }
}

/// The bot as it runs on `current`'s agent with `base`'s settings, also when that agent is no longer in its chain.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn running(base: &BotConfig, current: &BotConfig) -> BotConfig {
    match fallback::step_of(base, &fallback::key_of(current)) {
        Some(step) => fallback::effective(base, step),
        None => fallback::on(base, &fallback::chain::own_step(current)),
    }
}

/// Store-aware [`running`] including same-engine multi-profile rotation steps.
pub(super) fn running_in(store: &Store, base: &BotConfig, current: &BotConfig) -> BotConfig {
    match fallback::step_of_in(store, base, &fallback::key_of(current)) {
        Some(step) => fallback::effective_in(store, base, step),
        None => fallback::on(base, &fallback::chain::own_step(current)),
    }
}

/// A settings change from `old` to `base` while the bot runs as `current`, to run as `next`: a model `settle_model`
/// put its step on (its own model resting) stays, unless the step's own model is what changed.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn keep_settled_model(old: &BotConfig, base: &BotConfig, current: &BotConfig, next: &mut BotConfig) {
    let login = fallback::login::of(current);
    if fallback::login::of(next) != login {
        return;
    }
    let key = fallback::key_of(current);
    let (Some(was), Some(is)) = (fallback::step_of(old, &key), fallback::step_of(base, &key)) else { return };
    let (was, is) = (fallback::effective(old, was), fallback::effective(base, is));
    if was.model == is.model && was.model_options == is.model_options {
        next.model.clone_from(&current.model);
        next.model_options.clone_from(&current.model_options);
    }
}

/// Store-aware [`keep_settled_model`] including same-engine multi-profile rotation steps.
pub(super) fn keep_settled_model_in(
    store: &Store,
    old: &BotConfig,
    base: &BotConfig,
    current: &BotConfig,
    next: &mut BotConfig,
) {
    let login = fallback::login::of(current);
    if fallback::login::of(next) != login {
        return;
    }
    let key = fallback::key_of(current);
    let (Some(was), Some(is)) = (fallback::step_of_in(store, old, &key), fallback::step_of_in(store, base, &key))
    else {
        return;
    };
    let (was, is) = (fallback::effective_in(store, old, was), fallback::effective_in(store, base, is));
    if was.model == is.model && was.model_options == is.model_options {
        next.model.clone_from(&current.model);
        next.model_options.clone_from(&current.model_options);
    }
}

impl Actor {
    /// The step of the agent the bot is on (its own: 0).
    pub(super) fn step(&self) -> Option<usize> {
        fallback::step_of_in(&self.hub.store, &self.base, &fallback::key_of(&self.cfg))
    }

    /// Step `step`'s config with its currently resolved fallback model (`model_for_in`), so `usage::spent`
    /// evaluates the model this step will actually run rather than one already resting in `rest_model`.
    fn effective_for_usage(&self, step: usize, now: i64) -> BotConfig {
        let mut cfg = fallback::effective_in(&self.hub.store, &self.base, step);
        cfg.model = fallback::model_for_in(&self.hub.store, &self.base, step, now);
        cfg
    }

    /// Whether this turn passed over `key`, a login or a step on one (`fallback::step_key`).
    fn passed(&self, key: &str) -> bool {
        self.relay.tried.iter().chain(&self.relay.skipped).any(|l| l == key)
    }

    /// Whether this turn passed over step `step`, by its login or by the model it runs.
    fn passed_step(&self, step: usize, now: i64) -> bool {
        let login = fallback::login_in(&self.hub.store, &self.base, step);
        let model = fallback::model_for_in(&self.hub.store, &self.base, step, now);
        self.passed(&login) || self.passed(&fallback::step_key(&login, model.as_deref()))
    }

    /// The first step, in order, whose agent this turn hasn't failed on and that isn't resting. A signed-out agent
    /// rests too: the sign-in state an app last checked can be stale.
    fn next_step(&self, now: i64) -> Option<usize> {
        (0..fallback::steps_in(&self.hub.store, &self.base)).find(|&step| {
            !self.passed_step(step, now)
                && crate::usage::spent(&self.hub, &self.effective_for_usage(step, now)).is_none()
                && fallback::step_rest_in(&self.hub.store, &self.base, step, now).is_none()
        })
    }

    /// A turn the agent began by itself: no prompt of its own to send again, so the next agent is asked for the
    /// report instead.
    pub(super) fn relay_own_turn(&mut self) {
        self.relay.tried.clear();
        self.relay.failed.clear();
        self.relay.signed_out.clear();
        self.relay.stopped = None;
        self.relay.held = None;
        self.relay.new_attempt();
        self.relay.line = None;
        let text = prompt::note(NoteKind::ReportDue, OWN_TURN_NOTE);
        self.relay.attempt = Some(Attempt { lane: self.lane.clone(), entries: Vec::new(), text });
    }

    /// A turn of before the host restarted, taken over or resumed: as it was, so it can still move on.
    pub(super) fn relay_restored(&mut self, lane: &Lane, turn: Option<tried::Turn>) {
        let Some(turn) = turn else { return };
        self.turn_entries.clone_from(&turn.entries);
        self.relay.tried = turn.tried;
        self.relay.attempt = Some(Attempt { lane: lane.clone(), entries: turn.entries, text: turn.text });
    }

    /// `start_turn`, once the turn has its lane and number: picks the agent. Not for hidden turns.
    pub(super) async fn relay_turn(&mut self, lane: &Lane, entries: &[String], text: &str) {
        if !std::mem::take(&mut self.relay.retrying) {
            self.no_text_retried = false;
            self.transient_start_retries = 0;
            // The same messages again after a host restart: the agents they already failed on stay passed.
            self.relay.tried = tried::kept(&self.hub.store, &self.cfg.id, entries);
            self.relay.failed.clear();
            self.relay.signed_out.clear();
            self.relay.stopped = None;
            self.relay.held = None;
        }
        self.relay.new_attempt();
        self.relay.line = None;
        self.relay.attempt = Some(Attempt { lane: lane.clone(), entries: entries.to_vec(), text: text.to_owned() });
        self.keep_turn();
        let now = now_ms();
        // A spent login can't answer: rest it on the plan's reset time so every bot skips it and the chat says why.
        let cooldown_override = fallback::pool::cooldown_ms(&self.hub.store, &self.base);
        for step in 0..fallback::steps_in(&self.hub.store, &self.base) {
            let cfg = self.effective_for_usage(step, now);
            let Some(spent) = crate::usage::spent(&self.hub, &cfg) else {
                continue;
            };
            let key = fallback::login_in(&self.hub.store, &self.base, step);
            if rest::get(&self.hub.store, &key, now).is_none() {
                let resets = spent.resets_at;
                if let Some(rest) = rest::record_with_cooldown(
                    &self.hub.store,
                    &key,
                    Reason::UsageLimit,
                    now,
                    resets,
                    cooldown_override,
                ) {
                    fallback::tell_bots(&self.hub, &key);
                    tracing::info!(
                        bot = %self.cfg.id,
                        step,
                        agent = %cfg.backend,
                        profile_id = cfg.login_profile.as_deref().unwrap_or("default"),
                        until = rest.until,
                        "skipping a spent login"
                    );
                }
            }
        }
        let target = self.pick_step(now);
        self.left_signed_out_before(target, now);
        let from = self.cfg.clone();
        let was = self.step();
        let switched = fallback::login_in(&self.hub.store, &self.base, target) != fallback::login::of(&from);
        if switched {
            self.switch_to(target).await;
        }
        // A move after an agent that never started (a retry, or the next turn) tells the whole move, from the agent
        // the turn first left.
        if let Some(moved) = &mut self.relay.moved {
            moved.target = target;
        } else if switched {
            self.relay.moved = Some(Moved { from, stopped: self.relay.stopped, target });
        }
        // Another step on the same login is another model in the same session.
        self.settle_model(target, now).await;
        // Back up the chain, its rest over: the agent heading it, or one nearer it.
        if was.is_some_and(|w| target < w) {
            crate::analytics::agent_returned(&self.hub, &self.cfg.backend, crate::analytics::Returned::Auto);
        }
    }

    /// The step this turn starts on: the first, from the top of the chain, that isn't resting and this turn hasn't
    /// failed on. Going back to an agent whose rest ended, its usage is read again first: one still used up rests
    /// until its reset instead. When every step rests, the one that recovers first (`earliest_step`).
    fn pick_step(&mut self, now: i64) -> usize {
        while let Some(step) = self.next_step(now) {
            let login = fallback::login_in(&self.hub.store, &self.base, step);
            if !rest::returning(&self.hub.store, &login, now) {
                return step;
            }
            let on = fallback::effective_in(&self.hub.store, &self.base, step);
            let profile = Login::of(&self.hub.store, &on).profile;
            // The model it would run: another model's own limit doesn't hold the login back.
            let model = fallback::model_for_in(&self.hub.store, &self.base, step, now);
            let family = Family::of(&on.backend, model.as_deref());
            let resets = rest::reset_time(&self.hub.usage.locked(), &on.backend, profile.as_deref(), family, now);
            let Some(resets) = resets else {
                rest::note_return(&self.hub.store, &login, now);
                return step;
            };
            rest::record(&self.hub.store, &login, Reason::UsageLimit, now, Some(resets));
            fallback::tell_bots(&self.hub, &login);
        }
        self.earliest_step(now)
    }

    /// Of the steps this turn hasn't failed on, the one whose rest ends first (the bot's own agent when none is left).
    fn earliest_step(&self, now: i64) -> usize {
        (0..fallback::steps_in(&self.hub.store, &self.base))
            .filter(|&s| !self.passed_step(s, now))
            .min_by_key(|&s| fallback::step_rest_in(&self.hub.store, &self.base, s, now).map_or(i64::MAX, |r| r.until))
            .unwrap_or(0)
    }

    /// A message that joined the running turn (`steer`) goes with it to the next agent.
    pub(super) fn relay_joined(&mut self, entry_id: &str, text: &str) {
        if let Some(attempt) = &mut self.relay.attempt {
            attempt.entries.push(entry_id.to_owned());
            attempt.text = format!("{}\n\n{text}", attempt.text);
            self.keep_turn();
        }
    }

    /// A turn (or its retry) starting on step `target`: the agents before it that rest because a bot found them
    /// signed out ask to be signed in here too.
    fn left_signed_out_before(&mut self, target: usize, now: i64) {
        let signed_out = |s: &usize| {
            rest::get(&self.hub.store, &fallback::login_in(&self.hub.store, &self.base, *s), now)
                .is_some_and(|r| r.reason == Reason::SignedOut)
        };
        let login = |s| Login::of(&self.hub.store, &fallback::effective_in(&self.hub.store, &self.base, s));
        let skipped: Vec<Login> = (0..target).filter(signed_out).map(login).collect();
        for login in skipped {
            self.left_signed_out(&login);
        }
    }

    /// `start_turn`, once the agent the turn moved to has its session: the move goes in the chat.
    pub(super) fn tell_moved(&mut self) {
        let Some(moved) = self.relay.moved.take() else { return };
        // The chain came back round to the agent the turn first left.
        if fallback::login::of(&moved.from) != fallback::login::of(&self.cfg) {
            self.relay.line = self.tell_switch(&moved.from, moved.target, moved.stopped);
        }
    }

    /// `start_turn`, once the session is up (a new one, or the agent's own resumed): sets what the agent should hear
    /// first, and puts it on the chat line of the move. The main session gets a recap of the chat in a new session or
    /// a catch-up in its own; a retried turn gets what the agents before did. Not for hidden turns.
    /// Returns whether that already told the chat's earlier messages.
    #[must_use]
    pub(super) fn carry_in(&mut self) -> History {
        let mut carried = Vec::new();
        let mut owed = None;
        let mut resumed = false;
        let mut history = History::Untold;
        if self.slot().is_none() {
            // A host restart drops `relay.recap`; what the user's switch or move owes is kept.
            let kept = self.owed();
            let recap = self.relay.recap.take().or_else(|| kept.as_ref().map(|o| (o.from.clone(), o.session.clone())));
            if let Some((agent, session)) = recap {
                // Another login of the agent reopened the session it left (the main session is still that one, not one
                // opened for this message or since): it knows the conversation already.
                let reopened = |o: &handoff::Owed| o.session.is_some() && o.session == self.session_id;
                resumed = !self.session_fresh && kept.as_ref().is_some_and(|o| o.resume && reopened(o));
                if !resumed {
                    let change = kept.as_ref().map_or(Change::Agent, |o| o.change(&fallback::login::of(&self.cfg)));
                    if let Some((text, told)) = self.recap(&agent, session.as_deref(), change) {
                        history = told;
                        carried.push(text);
                    }
                }
                owed = kept;
            }
        }
        let user_switch = owed.as_ref().and_then(|o| o.line.clone());
        carried.extend(carry::takeover(&self.relay.failed));
        let text = (!carried.is_empty()).then(|| carried.join("\n\n"));
        let excerpt = text.as_deref().map(|t| carry::excerpt(t, LINE_CARRIED));
        // A move of the chain shows what it carried; the user's switch shows that or nothing (`handed_off`).
        let moved = self.relay.line.take().filter(|_| excerpt.is_some());
        for id in moved.iter().chain(&user_switch) {
            if let Some(mut line) = self.hub.store.entry(id) {
                line.data["agentSwitch"]["carried"] = excerpt.clone().into();
                if resumed && user_switch.as_ref() == Some(id) {
                    line.data["agentSwitch"]["resumed"] = true.into();
                }
                self.hub.set_entry(id, &line.data);
            }
        }
        // What was kept for this message is let go once the prompt went (`handed_off`).
        self.relay.handing_off = owed.is_some();
        self.relay.carried = text;
        history
    }

    /// What the chat calls the agent `cfg` runs: its name, with the login profile it runs on ("Claude Code
    /// (Work)"), and its model when the chain has another step on that login ("Claude Code · Opus"): what tells two
    /// steps on one agent apart.
    fn called(&self, cfg: &BotConfig) -> String {
        let name = self.named(&cfg.backend, cfg.login_profile.as_deref());
        let login = fallback::login::of(cfg);
        let shared = (0..fallback::steps(&self.base)).filter(|&s| fallback::login(&self.base, s) == login).count() > 1;
        match cfg.model.as_deref().filter(|_| shared) {
            Some(model) => format!("{name} · {}", Family::of(&cfg.backend, Some(model)).map_or(model, |f| f.name())),
            None => name,
        }
    }

    /// What the chat calls agent `backend` on `login_profile` (the computer's own login: none).
    pub(super) fn named(&self, backend: &str, login_profile: Option<&str>) -> String {
        fallback::named(&self.hub.store, backend, login_profile)
    }

    /// The chat line for a move from the agent `from` ran on to step `target`'s, `from` having stopped for `stopped`
    /// (`carry_in` adds what the new agent was told).
    fn tell_switch(&self, from: &BotConfig, target: usize, stopped: Option<(Reason, Option<i64>)>) -> Option<String> {
        let to = self.cfg.backend.clone();
        let from_login = fallback::login::of(from);
        let (from_name, to_name) = (self.called(from), self.called(&self.cfg));
        let from_profile = from.login_profile.clone();
        let to_profile = self.cfg.login_profile.clone();
        // Toward the bot's own agent, or away from one it no longer uses.
        let back =
            fallback::step_of_in(&self.hub.store, &self.base, &fallback::key_of(from)).is_none_or(|s| target < s);
        let from = from.backend.as_str();
        let (reason, until) = stopped
            .or_else(|| rest::get(&self.hub.store, &from_login, now_ms()).map(|r| (r.reason, Some(r.until))))
            .unzip();
        let until = until.flatten();
        let text = if back {
            format!("Back on {to_name}.")
        } else {
            let why = reason.map_or("can't answer right now", Reason::phrase);
            let when = until
                .filter(|_| reason == Some(Reason::UsageLimit))
                .map(|t| format!(" (resets {})", carry::in_words(t - now_ms())))
                .unwrap_or_default();
            format!("{from_name} {why}{when}. {to_name} carried on.")
        };
        let data = json!({
            "text": text,
            "style": "info",
            "agentSwitch": {
                "from": from,
                "to": to,
                "fromProfile": from_profile,
                "toProfile": to_profile,
                "sameEngineRotation": from == to,
                "back": back,
                "reason": reason,
                "resetsAt": until,
                "carried": null,
            },
        });
        self.line(data)
    }

    /// A notice with its own fields in the running turn's lane (or the bot's own chat between turns).
    fn line(&self, data: Value) -> Option<String> {
        match self.turn {
            Some(turn) => self.add(EntryKind::Notice, turn, data).map(|e| e.id),
            None => self.main_line(&data),
        }
    }

    /// A notice with its own fields in the bot's own chat.
    fn main_line(&self, data: &Value) -> Option<String> {
        let main = Lane::main(&self.base.id);
        let entry = self.hub.add_entry(&main, EntryKind::Notice, self.hub.store.max_turn(&self.base.id), data);
        entry.map(|e| e.id)
    }

    /// The main session is left (a move to another agent, or its agent starts again and can't reopen it): the next
    /// one hears the conversation so far with this agent. A recap still owed is of an agent before it, which this one
    /// never got to answer.
    pub(super) fn owe_recap(&mut self) {
        if self.relay.recap.is_none() {
            self.relay.recap = Some((self.cfg.backend.clone(), self.session_id.clone()));
        }
    }

    /// What the agent the main session just moved to should hear first: a catch-up when it resumed its own
    /// session, a recap of the conversation when it started a new one. Only the user's messages and the bot's
    /// replies count, never from before the user last started a new session. `change`: what the user changed.
    /// Also returns whether it tells earlier messages.
    fn recap(&self, from: &str, from_session: Option<&str>, change: Change) -> Option<(String, History)> {
        // A session the agent never left is new, also one an agent's `/command` opened before this message.
        let left = self.left().filter(|_| !self.session_fresh);
        let (kind, room, text, history) = if let Some(left) = left {
            // A catch-up isn't sized to the agent's window.
            (Carried::CatchUp, None, self.catch_up_text(left)?, History::Carried)
        } else {
            let room = match change {
                Change::Rewind => Some(carry::rewind_room(self.agent_window())),
                _ => self.agent_window().map(carry::room),
            };
            let kind = match change {
                Change::Agent => Carried::Recap,
                Change::Folder => Carried::Move,
                Change::Model => Carried::Model,
                Change::Rewind => Carried::Rewind,
            };
            let (text, history) = self.recap_text(from, from_session, room, change)?;
            (kind, room, text, history)
        };
        let on_profile = Login::of(&self.hub.store, &self.cfg).profile.is_some();
        crate::analytics::handoff_carried(&self.hub, &self.cfg.backend, on_profile, kind, text.len(), room.is_some());
        Some((text, history))
    }

    /// The main chat's last entry when the user last started a new session: no agent hears what came before it.
    fn fresh(&self) -> i64 {
        self.hub.store.kv_get(&park::fresh_key(&self.base.id)).and_then(|v| v.parse().ok()).unwrap_or(0)
    }

    /// The main chat's messages after `after`, without the running turn's own.
    fn main_messages(&self, after: i64) -> Option<Vec<Entry>> {
        let current = self.relay.attempt.as_ref().map(|a| a.entries.as_slice()).unwrap_or_default();
        let mut entries = self.hub.store.messages_after(&Lane::main(&self.base.id), after, READ).ok()?;
        entries.retain(|e| !current.contains(&e.id));
        Some(entries)
    }

    /// The main chat's last entry when the main session last left the agent the bot is on.
    fn left(&self) -> Option<i64> {
        let key = park::left_key(&self.base.id, &fallback::login::of(&self.cfg));
        self.hub.store.kv_get(&key).and_then(|v| v.parse().ok())
    }

    /// For an agent back in the session it had: what was said, and what the other agents did, since it `left`.
    fn catch_up_text(&self, left: i64) -> Option<String> {
        let since = left.max(self.fresh());
        let ledger = self.ledger(since);
        carry::catch_up(&carry::said(&self.main_messages(since)?), ledger.as_ref())
    }

    /// For an agent in a new session: the conversation so far with agent `from` (in its session `from_session`),
    /// within `room` bytes, told as what the user `change`d. Even on a thread's first turn (no earlier completed
    /// messages yet), still emits `<handoff>` when the failing attempt left a compaction summary, open plan or ledger.
    fn recap_text(
        &self,
        from: &str,
        from_session: Option<&str>,
        room: Option<usize>,
        change: Change,
    ) -> Option<(String, History)> {
        let bot = &self.base.id;
        let fresh = self.fresh();
        let entries = self.main_messages(fresh)?;
        let said = carry::said(&entries);
        // The open plan and the ledger, as far back as the messages read (or since fresh on the first turn).
        let oldest = entries.first().map_or(fresh, |e| e.seq).max(fresh);
        let from = fallback::name(from);
        let summary = from_session
            .and_then(|s| self.hub.store.kv_get(&crate::chat::handoff::summary_key(bot, s)))
            .filter(|s| !s.trim().is_empty());
        let plan = self
            .hub
            .store
            .last_of_kind(&Lane::main(bot), EntryKind::Plan, oldest)
            .map(|e| crate::chat::handoff::plan_text(&e.data))
            .filter(|p| !p.trim().is_empty());
        let ledger = self.ledger(oldest);
        if said.is_empty() && summary.is_none() && plan.is_none() && ledger.is_none() {
            return None;
        }
        let recap = carry::Recap {
            from: &from,
            summary: summary.as_deref(),
            said: &said,
            plan: plan.as_deref(),
            // An agent on its own (`BotConfig::plain`) has no search_history to read further back with.
            bookmark: entries.last().filter(|_| !self.cfg.plain).map(|e| e.id.as_str()),
            ledger: ledger.as_ref(),
            room,
            change,
        };
        let history = if said.is_empty() { History::Untold } else { History::Carried };
        Some((recap.text(), history))
    }

    /// The ledger of what agents did in the main chat after `after`, before this turn (`carry::ledger`).
    fn ledger(&self, after: i64) -> Option<prompt::Element> {
        let bot = &self.base.id;
        // This turn's own calls go with the takeover (`so_far`). A room's turns are numbered apart from the main
        // chat's, and their calls aren't in it.
        let running = self.turn.filter(|_| self.lane.chat == *bot);
        let tools = self.hub.store.tools_after(&Lane::main(bot), after, running, carry::ledger::READS);
        let tools = tools.unwrap_or_else(|error| {
            tracing::warn!(bot = %bot, error = format!("{error:#}"), "couldn't read the tool calls for a handoff");
            Vec::new()
        });
        carry::ledger::Ledger::of(&tools, &self.hub.dev_servers.active(bot)).render()
    }

    /// The window this agent last reported in the bot's own chat, in tokens.
    fn agent_window(&self) -> Option<u64> {
        window(&self.hub.store, &self.base.id, &fallback::login::of(&self.cfg))
    }

    /// Keeps the window this agent reports, in tokens: what a recap for it may fill a share of (`carry::room`). The
    /// agent's last, so a model changed since counts from its next turn. Returns whether it changed.
    pub(super) fn note_agent_window(&self, size: u64) -> bool {
        if size == 0 || self.agent_window() == Some(size) {
            return false;
        }
        let key = agent_window_key(&self.base.id, &fallback::login::of(&self.cfg));
        if let Err(error) = self.hub.store.kv_set(&key, &size.to_string()) {
            tracing::warn!(bot = %self.base.id, error = format!("{error:#}"), "couldn't record the agent's window");
            return false;
        }
        true
    }

    /// What the failing attempt did (`carry::so_far`): files it changed, commands it ran, other actions, messages it
    /// sent the user and its last progress notes. Call once its streamed text is flushed (`end_seg`).
    fn so_far(&self) -> Option<String> {
        let mut tools: Vec<_> = self.tools.values().filter_map(|id| self.hub.store.entry(id)).collect();
        tools.sort_by_key(|e| e.seq);
        let notes: Vec<String> = self
            .turn_notes
            .iter()
            .filter_map(|id| self.hub.store.entry(id))
            .filter_map(|e| e.data["text"].as_str().map(str::to_owned))
            .collect();
        carry::so_far(&tools, &self.sent, &notes)
    }

    /// The turn failed with `error`: when it may move on and another agent can take it, starts it again there.
    /// Whether the turn is handled (running again, or its failure reported).
    pub(super) async fn fall_back(&mut self, error: &anyhow::Error, done_tx: &mpsc::UnboundedSender<Done>) -> bool {
        if self.stop_requested || self.routine_timed_out || self.compacting.is_some() || self.turn.is_none() {
            return false;
        }
        let reason = fallback::reason::of(error);
        if self.went_offline(reason).await {
            return false;
        }
        let Some(reason) = reason else {
            return false;
        };
        self.fall_back_with_reason(reason, error, done_tx).await
    }

    pub(super) async fn fall_back_empty(&mut self, done_tx: &mpsc::UnboundedSender<Done>) -> bool {
        if self.stop_requested || self.routine_timed_out || self.compacting.is_some() || self.turn.is_none() {
            return false;
        }
        self.fall_back_with_reason(Reason::EmptyReply, &anyhow::anyhow!("agent finished without a reply"), done_tx)
            .await
    }

    fn backpressure_kind(reason: Reason) -> Option<crate::concurrency::BackpressureKind> {
        match reason {
            Reason::RateLimited => Some(crate::concurrency::BackpressureKind::RateLimit),
            Reason::UsageLimit => Some(crate::concurrency::BackpressureKind::UsageLimit),
            Reason::Overloaded => Some(crate::concurrency::BackpressureKind::Overloaded),
            Reason::OutOfCredits
            | Reason::SignedOut
            | Reason::NotStarting
            | Reason::ModelMissing
            | Reason::ModeMissing
            | Reason::EmptyReply => None,
        }
    }

    async fn fall_back_with_reason(
        &mut self,
        mut reason: Reason,
        error: &anyhow::Error,
        done_tx: &mpsc::UnboundedSender<Done>,
    ) -> bool {
        let Some(attempt) = self.relay.attempt.clone() else {
            if let Some(kind) = Self::backpressure_kind(reason) {
                self.hub.concurrency.record_backpressure(kind, &self.cfg.backend);
            }
            if !self.base.fallbacks.is_empty() {
                crate::analytics::fallback_missed(&self.hub, &self.cfg.backend, crate::analytics::Missed::NoAttempt);
            }
            return false;
        };
        let mut start_error: Option<anyhow::Error> = None;
        loop {
            if let Some(kind) = Self::backpressure_kind(reason) {
                self.hub.concurrency.record_backpressure(kind, &self.cfg.backend);
            }
            let now = now_ms();
            let (agent, key) = (self.cfg.backend.clone(), fallback::login::of(&self.cfg));
            let login = Login::of(&self.hub.store, &self.cfg);
            if reason == Reason::SignedOut {
                self.note_signed_out(&login);
            }
            let failed = start_error.as_ref().unwrap_or(error);
            // A model's own limit (Fable's weekly one, the login's others left; or one the chain has another model on
            // this login for): the same login goes on with its next model (`settle_model`), the login itself doesn't
            // rest.
            let on_model = self.model_scoped(reason, now);
            let rest = if on_model {
                self.rest_model(reason, failed, now)
            } else {
                self.rest_failed(reason, &login, failed, now)
            };
            let passed = if on_model { fallback::key_of(&self.cfg) } else { key };
            if matches!(reason, Reason::ModelMissing | Reason::ModeMissing) {
                self.relay.skipped.push(passed.clone());
            }
            self.relay.tried.push(passed);
            self.keep_turn();
            let Some(next) = self.next_step(now) else {
                self.relay.exhausted = true;
                tracing::warn!(
                    bot = %self.cfg.id,
                    agent = %agent,
                    profile_id = login.profile.as_deref().unwrap_or("default"),
                    reason = ?reason,
                    tried_count = self.relay.tried.len(),
                    "all profiles and fallbacks exhausted for turn"
                );
                // No agent answers the turn's messages: they go out again once the first one left signed out is
                // signed in (the last agent's own card holds them only when there is none, `held_for_sign_in`).
                // Unless they go out again by themselves once an agent's limit ends (`resend_at`).
                let held = self.relay.signed_out.first().filter(|_| !self.turn_entries.is_empty());
                if let Some(first) = held.filter(|_| self.resend_at().is_none()).cloned() {
                    let entries = self.turn_entries.clone();
                    self.sign_in_card(&first, &entries);
                }
                return match start_error {
                    Some(e) => {
                        self.start_failed(&e);
                        true
                    }
                    None => false,
                };
            };
            if reason == Reason::SignedOut {
                self.left_signed_out(&login);
            }
            self.report_turn(false, Some(failed), "error");
            let next_cfg = fallback::effective_in(&self.hub.store, &self.base, next);
            let to = Login::of(&self.hub.store, &next_cfg);
            let on_profile = login.profile.is_some() || to.profile.is_some();
            tracing::info!(
                bot = %self.cfg.id,
                from_agent = %agent,
                from_profile = login.profile.as_deref().unwrap_or("default"),
                to_agent = %to.backend,
                to_profile = to.profile.as_deref().unwrap_or("default"),
                same_engine = (agent == to.backend),
                reason = ?reason,
                "rotating to next available login"
            );
            let kind = if fallback::login_in(&self.hub.store, &self.base, next) == fallback::login::of(&self.cfg) {
                crate::analytics::StepKind::Model
            } else {
                crate::analytics::StepKind::Login
            };
            // Its streamed text is flushed first, so the summary holds its last note; a tool still open reads
            // "didn't finish" there, before `close_attempt` marks it failed.
            self.end_seg(false);
            let done = self.so_far();
            let done_bytes = done.as_ref().map_or(0, String::len);
            crate::analytics::agent_fell_back(&self.hub, &agent, on_profile, reason, kind, done_bytes);
            self.relay.failed.push(carry::Failed { agent: self.called(&self.cfg), reason, done });
            self.relay.stopped = Some((reason, rest.map(|r| r.until)));
            self.close_attempt(true);
            self.relay.retrying = true;
            match self.start_turn(attempt.lane.clone(), &attempt.entries, &attempt.text, false, done_tx).await {
                Ok(()) => {
                    // No messages: what goes out is the host's note, never the user's words for memory. A room
                    // turn's are the room's, as `start_turn` reads them.
                    if attempt.entries.is_empty() {
                        self.turn_text = self.room_words();
                    }
                    return true;
                }
                Err(e) => {
                    if let Some(cancelled) = e.downcast_ref::<super::PermitWaitCancelled>() {
                        self.handle_permit_cancel(*cancelled).await;
                        return true;
                    }
                    let Some(r) = fallback::reason::of(&e) else {
                        self.start_failed(&e);
                        return true;
                    };
                    reason = r;
                    start_error = Some(e);
                }
            }
        }
    }

    /// The agent the turn just failed on (`login`) rests for `reason` (until its usage resets, read for the model it
    /// ran); every bot on it shows that. Its rest, unless the reason doesn't rest it.
    fn rest_failed(&self, reason: Reason, login: &Login, error: &anyhow::Error, now: i64) -> Option<rest::Rest> {
        let key = fallback::login::of(&self.cfg);
        // With another model of the chain on this login, the login rests until its own windows reset, and the model's
        // own used-up window (Opus's weekly one) rests that model alone: the next model there comes back first.
        let shared = self.step().is_some_and(|s| fallback::shares_login_in(&self.hub.store, &self.base, s));
        let model_reset = if shared { self.model_window_reset() } else { None };
        if let Some(until) = model_reset {
            self.record_model_rest(reason, now, Some(until));
        }
        let family = if shared { None } else { Family::of(&self.cfg.backend, self.cfg.model.as_deref()) };
        let usage = self.hub.usage.locked();
        let resets = rest::reset_time(&usage, &self.cfg.backend, login.profile.as_deref(), family, now)
            .or_else(|| fallback::reason::parse_resets_at(&error.to_string(), now));
        drop(usage);
        let cooldown_override = fallback::pool::cooldown_ms(&self.hub.store, &self.base);
        let rest = rest::record_with_cooldown(&self.hub.store, &key, reason, now, resets, cooldown_override)?;
        tracing::info!(
            bot = %self.cfg.id,
            agent = %self.cfg.backend,
            profile_id = login.profile.as_deref().unwrap_or("default"),
            profile_label = %self.called(&self.cfg),
            reason = ?reason,
            until = rest.until,
            failures = rest.failures,
            "profile entered cooldown"
        );
        fallback::tell_bots(&self.hub, &key);
        if rest.flapped {
            crate::analytics::fallback_flapped(&self.hub, &self.cfg.backend, reason);
        }
        Some(rest)
    }

    /// The turn moves past agent `agent`, signed out: its sign-in card goes in the chat, holding no message (the next
    /// agent answers them, unless none can: `fall_back`). Signing in there brings the bot back (`fallback::signed_in`).
    /// Once per turn.
    fn left_signed_out(&mut self, login: &Login) {
        if codync_agent::backends::harness(&login.backend).is_some() && !self.relay.signed_out.contains(login) {
            self.relay.signed_out.push(login.clone());
            self.sign_in_card(login, &[]);
        }
    }

    /// The messages the sign-in card of the agent this turn ended on holds: none when the card of an agent the turn
    /// left signed out holds them already (`fall_back` ran out of agents), so they go out again once.
    pub(super) fn held_for_sign_in(&self) -> &[String] {
        if self.relay.exhausted && !self.relay.signed_out.is_empty() { &[] } else { &self.turn_entries }
    }

    /// The agent this turn is on needs a sign-in (`invite_sign_in`): its messages go back to the top of the chain once
    /// an agent above it recovers by time (`back_to_top`, read by `resend_at`). Whether they do, so its card holds none.
    pub(super) fn go_back_to_top_when_ready(&mut self) -> bool {
        self.relay.back_to_top = !self.relay.exhausted && self.earlier_back_at(now_ms()).is_some();
        self.resend_at().is_some()
    }

    /// A hidden turn (a compaction, a resume) stays on its agent and isn't started again elsewhere.
    pub(super) fn hidden_turn(&mut self) {
        self.relay.attempt = None;
        self.relay.moved = None;
        self.relay.retrying = false;
        self.relay.new_attempt();
        self.relay.held = None;
    }

    /// The failure notice: with a failure that moves on, a bot without fallbacks offers to add one, and a bot whose
    /// agents all failed this turn (`fall_back` ran out of them) says how each one is. It carries the turn's stop
    /// `reason` (see `stop_notice`).
    pub(super) fn failure_notice(&mut self, error: &anyhow::Error, text: &str, reason: &str) {
        let mut data = json!({"text": text, "style": NoticeStyle::Error, "stopReason": reason});
        if self.relay.offline {
            return self.offline_notice(data, text);
        }
        // Every agent rests: the turn waits for the first to recover and goes out again then (`fallback::resend`).
        // The notice says so once it joins the wait (`wait_for_reset`): one a dead host left out of it says nothing.
        let resend = self.resend_at().filter(|at| self.hold_until(*at));
        if let Some(at) = resend {
            data["resend"] = json!(fallback::resend::Notice { at, state: fallback::resend::State::Pending });
        }
        let total_steps = fallback::steps_in(&self.hub.store, &self.base);
        let matched_reason = fallback::reason::of(error);
        if matches!(
            matched_reason,
            Some(Reason::UsageLimit | Reason::OutOfCredits | Reason::RateLimited | Reason::Overloaded)
        ) && self.base.fallbacks.is_empty()
        {
            data["addFallback"] = true.into();
        }
        if matched_reason.is_some() && self.relay.exhausted && total_steps > 1 {
            data["text"] = format!("{text}\n\n{}", self.chain_note()).into();
            data["chainStatus"] = json!(fallback::pool::status_summary(&self.hub.store, &self.base, now_ms()));
        }
        // A thread's offer to add a fallback is the user's to take, in its bot's chat; its own transcript keeps the
        // failure.
        // There it ends no turn of the bot's own: no `stopReason` (`codync-host send --wait` reads one as its end).
        if self.cfg.in_box()
            && let Some(offer) = data.as_object_mut().and_then(|d| d.remove("addFallback"))
        {
            self.add_for_user(
                EntryKind::Notice,
                json!({"text": data["text"], "style": data["style"], "addFallback": offer}),
            );
        }
        let notice = self.line(data);
        if let Some(at) = resend {
            self.wait_for_reset(at, notice);
        }
    }

    /// How each agent of the chain is: "No agent in this bot's list could answer: Claude Code reached its usage
    /// limit (resets in 2 h); Codex is rate limited (back in 4 min)."
    fn chain_note(&self) -> String {
        let now = now_ms();
        let parts: Vec<String> = (0..fallback::steps_in(&self.hub.store, &self.base))
            .map(|s| {
                let agent = self.called(&fallback::effective_in(&self.hub.store, &self.base, s));
                match fallback::step_rest_in(&self.hub.store, &self.base, s, now) {
                    Some(r) => {
                        let when = if r.reason == Reason::UsageLimit { "resets" } else { "back" };
                        let wait = carry::in_words(r.until - now);
                        format!("{agent} {} ({when} {wait})", r.reason.phrase())
                    }
                    None => format!("{agent} couldn't answer"),
                }
            })
            .collect();
        format!("No agent in this bot's list could answer: {}.", parts.join("; "))
    }

    /// A turn that couldn't start: on the next agent if one can take it, otherwise the failure as usual.
    /// Returns `true` when the queued-turn loop should stop processing further turns (`Stop`/`Shutdown`).
    pub(super) async fn start_error(&mut self, error: anyhow::Error, done_tx: &mpsc::UnboundedSender<Done>) -> bool {
        if let Some(cancelled) = error.downcast_ref::<super::PermitWaitCancelled>() {
            return self.handle_permit_cancel(*cancelled).await;
        }
        // Once taken, even a fallback/retry must not replay a handoff whose prompt acceptance wasn't observed.
        self.abandon_taken_handoff();
        if !self.stop_requested
            && !self.relay.retrying
            && self.transient_start_retries < super::MAX_TRANSIENT_START_RETRIES
            && super::is_transient_start_error(&error)
        {
            self.transient_start_retries += 1;
            tracing::info!(bot = %self.cfg.id, error = format!("{error:#}"), "retrying a transient start once");
            self.kill_agent().await;
            tokio::time::sleep(super::TRANSIENT_START_RETRY_DELAY).await;
            let attempt = self.relay.attempt.clone();
            if let Some(attempt) = attempt {
                match self.start_turn(attempt.lane, &attempt.entries, &attempt.text, false, done_tx).await {
                    Ok(()) => return false,
                    Err(retry_err) => {
                        if let Some(cancelled) = retry_err.downcast_ref::<super::PermitWaitCancelled>() {
                            return self.handle_permit_cancel(*cancelled).await;
                        }
                    }
                }
            }
        }
        self.transient_start_retries = 0;
        if !self.fall_back(&error, done_tx).await {
            self.start_failed(&error);
        }
        self.shutting_down
    }

    /// The agent answered a turn: whatever rest it had is over.
    pub(super) fn agent_answered(&mut self) {
        fallback::end_rest(&self.hub, &fallback::login::of(&self.cfg));
    }

    /// `switchBack`: the bot's own agent again, now when idle, or for its next turn.
    pub(super) async fn switch_back(&mut self) {
        let own = fallback::login(&self.base, 0);
        fallback::end_rest(&self.hub, &own);
        // Its own model's limit too: the user asked for it.
        self.clear_own_model();
        if self.turn.is_some() {
            return;
        }
        let was = self.step();
        if fallback::login::of(&self.cfg) != own {
            let from = self.cfg.clone();
            self.idle_relay();
            self.switch_to(0).await;
            self.tell_switch(&from, 0, None);
        }
        // Another model on its own login, a step of the chain or the one its own model's limit put it on.
        self.settle_model(0, now_ms()).await;
        if was != Some(0) {
            crate::analytics::agent_returned(&self.hub, &self.cfg.backend, crate::analytics::Returned::Manual);
        }
    }

    /// Returns an idle bot from a fallback step to Step 0 after Step 0's primary agent, login or model changed, unless
    /// an unannounced move down the chain is still pending (`tell_moved`).
    pub(super) async fn return_after_primary_change(&mut self) {
        if self.relay.moved.is_none() {
            self.switch_back().await;
        }
    }

    /// After a settings change: forgets parked sessions of agents whose step changed or left the chain, and moves an
    /// idle bot off an agent it no longer uses.
    pub(super) async fn settle_chain(&mut self, old: &BotConfig) {
        self.forget_changed(old);
        // A model or mode the agent lacked may be one the bot no longer asks for.
        self.relay.skipped.clear();
        if self.step().is_none() && self.turn.is_none() {
            let from = self.cfg.clone();
            self.idle_relay();
            let target = self.next_step(now_ms()).unwrap_or(0);
            self.switch_to(target).await;
            self.tell_switch(&from, target, None);
        } else {
            self.mark_step();
        }
    }

    /// Between turns: the last turn's place in the chain is over, not the recap the main session still owes.
    fn idle_relay(&mut self) {
        self.relay = Relay { recap: self.relay.recap.take(), ..Relay::default() };
    }
}

#[cfg(test)]
pub(in crate::agent::bot) mod tests {
    use super::*;
    use crate::hub::Hub;
    use crate::identity::Identity;

    #[test]
    fn a_bot_keeps_running_an_agent_that_left_its_chain_until_it_moves_off() {
        let mut base: BotConfig =
            serde_json::from_value(json!({"id": "b", "name": "B", "backend": "claude", "model": "opus"})).expect("bot");
        let mut on_codex = base.clone();
        on_codex.backend = "codex".into();
        on_codex.model = Some("gpt-5.5".into());
        base.description = "new instructions".into();
        let cfg = running(&base, &on_codex);
        assert_eq!((cfg.backend.as_str(), cfg.model.as_deref()), ("codex", Some("gpt-5.5")));
        assert_eq!(cfg.description, "new instructions");
        assert_eq!(running(&base, &base).backend, "claude");
    }

    #[test]
    fn a_settings_change_keeps_the_model_a_models_limit_moved_to() {
        let old: BotConfig =
            serde_json::from_value(json!({"id": "b", "name": "B", "backend": "claude", "model": "fable"}))
                .expect("bot");
        let on_opus = BotConfig { model: Some("opus".into()), ..old.clone() };
        let renamed = BotConfig { name: "Renamed".into(), ..old.clone() };
        let mut next = fallback::effective(&renamed, 0);
        keep_settled_model(&old, &renamed, &on_opus, &mut next);
        assert_eq!(next.model.as_deref(), Some("opus"), "Fable still rests");
        assert_eq!(next.name, "Renamed");

        let sonnet = BotConfig { model: Some("sonnet".into()), ..old.clone() };
        let mut next = fallback::effective(&sonnet, 0);
        keep_settled_model(&old, &sonnet, &on_opus, &mut next);
        assert_eq!(next.model.as_deref(), Some("sonnet"), "the user picked another model");
    }

    /// A host killed between a failed turn's notice and the turn's end used to resume the turn and send it again too.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_turn_that_waits_to_go_out_again_is_not_resumed_by_a_restart_too() {
        use super::super::test_support::{turbo_cfg, turbo_test_actor};
        crate::agent::init_runtime();
        for offline in [false, true] {
            let dir = std::env::temp_dir().join(format!("codync-resend-{}", uuid::Uuid::new_v4()));
            let cfg = turbo_cfg("resends", &dir, None, false);
            let hub = crate::chat::calls::context::tests::hub();
            let mut fixture = turbo_test_actor(hub.clone(), cfg, &dir, codync_network::Access::Allow, None).await;
            let actor = &mut fixture.actor;
            actor.turn = Some(1);
            actor.relay.attempt =
                Some(Attempt { lane: actor.lane.clone(), entries: vec!["e1".into()], text: "go".into() });
            actor.relay.exhausted = !offline;
            actor.relay.offline = offline;
            let (store, id) = (&hub.store, actor.cfg.id.clone());
            let login = fallback::login::of(&actor.cfg);
            rest::record(store, &login, Reason::UsageLimit, now_ms(), Some(now_ms() + 3_600_000));
            actor.set_inflight(true);
            assert!(crate::agent::bot::resumable(store, &id), "the turn runs");

            actor.failure_notice(&anyhow::anyhow!("out of usage"), "The agent failed", "error");
            let notices = hub.store.history(&id, i64::MAX, 10).expect("the chat reads");
            let state = notices.iter().find_map(|e| e.data["resend"]["state"].as_str());
            assert_eq!(state, (!offline).then_some("pending"), "its notice says when a limit's wait ends");
            assert!(fallback::resend::waits(store, &id), "its messages go out again");
            assert!(!crate::agent::bot::resumable(store, &id), "so a restart doesn't resume it as well");
        }
    }

    /// A sign-in that sends the turn just before its notice joins the wait used to make it wait, and go out, again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_turn_sent_before_its_notice_joined_the_wait_doesnt_wait_again() {
        use super::super::test_support::{turbo_cfg, turbo_test_actor};
        crate::agent::init_runtime();
        let dir = std::env::temp_dir().join(format!("codync-resend-{}", uuid::Uuid::new_v4()));
        let hub = crate::chat::calls::context::tests::hub();
        let cfg = turbo_cfg("resends", &dir, None, false);
        let mut fixture = turbo_test_actor(hub.clone(), cfg, &dir, codync_network::Access::Allow, None).await;
        let actor = &mut fixture.actor;
        actor.relay.attempt = Some(Attempt { lane: actor.lane.clone(), entries: vec!["e1".into()], text: "go".into() });
        let notice = hub.add_entry(&actor.lane, EntryKind::Notice, 1, &json!({"text": "out of usage"}));
        let notice = notice.expect("a notice").id;

        // Nothing waits any more: the sign-in took the waiting turn and sent it.
        actor.wait_for_reset(now_ms() + 3_600_000, Some(notice.clone()));
        assert!(!fallback::resend::waits(&hub.store, &actor.cfg.id), "its messages went out already");
        assert_eq!(hub.store.entry(&notice).expect("kept").data["resend"]["state"], "sent");
    }

    /// `resumed_too` is the bug of one turn both resumed and sent again, not a newer turn cut off while one waits.
    #[tokio::test]
    async fn only_a_waiting_turn_that_is_also_resumed_is_reported() {
        crate::agent::init_runtime();
        for (started_after, reported) in [(-1, 1), (1, 0)] {
            let hub = crate::chat::calls::context::tests::hub();
            let cfg = crate::chat::calls::context::tests::bot("b", "B", "/tmp");
            hub.store.save_bot(&cfg).expect("saved");
            let notice = hub.add_entry(&Lane::main("b"), EntryKind::Notice, 1, &json!({"text": "out of usage"}));
            let notice = notice.expect("a notice");
            let wait = json!({"at": now_ms() + 3_600_000, "entries": ["e1"], "notices": [notice.id]});
            hub.store.kv_set_json("fallback.resend.b", &wait).expect("it waits");
            let started = (notice.created_at + started_after).to_string();
            hub.store.kv_set("turn.inflight.b", &started).expect("a turn runs");

            crate::agent::bot::spawn(hub.clone(), cfg).task.abort();
            let events = hub.analytics.take_events();
            let twice = |e: &&Value| e["event"] == "resend" && e["properties"]["outcome"] == "resumed_too";
            assert_eq!(events.iter().filter(twice).count(), reported, "{events:?}");
        }
    }

    #[cfg(test)]
    pub(in crate::agent::bot) fn actor_with(cfg: BotConfig, hub: std::sync::Arc<Hub>) -> Actor {
        let dreamer = mpsc::unbounded_channel().0;
        let lane = Lane::main(&cfg.id);
        Actor {
            hub,
            base: cfg.clone(),
            cfg,
            conn: None,
            session_id: None,
            run_sessions: std::collections::HashMap::new(),
            lane,
            turn_session: None,
            active_group: None,
            active_request: None,
            active_workflow: None,
            routine_deadline: None,
            routine_timed_out: false,
            turn_deadline: None,
            turn_timed_out: false,
            last_progress: None,
            turn_silent_timed_out: false,
            no_text_retried: false,
            transient_start_retries: 0,
            session_fresh: false,
            model_moved: false,
            fork_failed: false,
            unfiled: super::super::codex_section::Unfiled::default(),
            profile_resend: std::collections::HashSet::new(),
            compacting: None,
            raw_prompt: false,
            handoff: None,
            handoff_card: None,
            pending_session: None,
            handoff_tx: None,
            compaction_notice: None,
            dreamer,
            turn_text: None,
            versions: crate::agent::versions::Saves::default(),
            turn_entries: Vec::new(),
            turn_all_entries: Vec::new(),
            turn_call: None,
            turn_memory_revision: String::new(),
            told: None,
            turn_reminders: 0,
            turn_context_bytes: 0,
            announce: None,
            first_prompt: None,
            turn: None,
            queue: std::collections::VecDeque::new(),
            steers_in_flight: std::collections::HashMap::new(),
            held_done: None,
            joined_failure: None,
            task_source: crate::chat::work::Source::Bot,
            turn_carried: None,
            reply_hops: None,
            host_turn: None,
            question: None,
            reports: Vec::new(),
            prompt_call: None,
            seg: super::super::Seg::None,
            tools: std::collections::HashMap::new(),
            detached_before: None,
            agent_turn: None,
            done_tx: None,
            plan_entry: None,
            last_text: None,
            turn_notes: Vec::new(),
            sent: Vec::new(),
            reacted: super::super::Reacted::No,
            joined: false,
            unheard: Vec::new(),
            files: super::super::files::FileShares::default(),
            perms: std::collections::HashMap::new(),
            asked: std::collections::HashMap::new(),
            open_card: None,
            stop_requested: false,
            prompt_sent: None,
            stopped_for_message: false,
            cancel_deadline: None,
            heard: std::time::Instant::now(),
            exit_tail: None,
            agent_error: None,
            agent_text: String::new(),
            refusal_mentions_limit: false,
            restart_before_turn: false,
            restart_when_free: false,
            restart_after_turn: false,
            launched_remote_workspace: None,
            fast_support: super::super::FastModeSupport::default(),
            idle_checked: std::time::Instant::now(),
            own_turn_due: None,
            detached_checked: std::time::Instant::now(),
            relay: Relay::default(),
            prompt_id: None,
            turn_permit: None,
            cmd_rx: None,
            pending_cmds: std::collections::VecDeque::new(),
            shutting_down: false,
            defer_queue_start: false,
            permit_wait_cancelled: false,
            switch_timeout_override: None,
            turn_turbo: false,
            rewinding: None,
        }
    }

    fn test_hub(dir: &std::path::Path, file_db: bool) -> std::sync::Arc<Hub> {
        let store = if file_db {
            Store::open(&dir.join("codync.db")).expect("open file store")
        } else {
            Store::open(std::path::Path::new(":memory:")).expect("open mem store")
        };
        Hub::new(store, "test-host".into(), Identity::load_or_create(dir).expect("identity"), "token".into(), 0)
    }

    fn setup_signed_in_profiles(store: &Store, backend: &str, ids: &[&str]) {
        let pairs: Vec<(&str, &str)> = ids.iter().map(|id| (*id, backend)).collect();
        crate::agent::login_profiles::tests::insert(store, &pairs);
        for id in ids {
            crate::agent::login_profiles::note_signed_in(store, id, true);
        }
    }

    #[tokio::test]
    async fn same_engine_rotation_sequences_profiles_degrades_to_fallback_and_recovers() {
        let dir = std::env::temp_dir().join(format!("codync-bot-rotate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = test_hub(&dir, false);
        setup_signed_in_profiles(&hub.store, "claude", &["p1", "p2", "p3"]);

        let mut base: BotConfig = serde_json::from_value(json!({
            "id": "b1",
            "name": "B1",
            "backend": "claude",
            "loginProfile": "p1",
            "cwd": dir.to_string_lossy(),
            "fallbacks": [{"backend": "codex"}]
        }))
        .unwrap();
        hub.store.save_bot(&base).unwrap();
        hub.store
            .kv_set(
                "rotate.b1",
                &json!({"enabled": true, "profiles": ["p1", "p2", "p3"], "cooldownMs": 60000}).to_string(),
            )
            .unwrap();
        base = hub.store.bot("b1").unwrap().unwrap().config;

        // Effective chain: p1 -> p2 -> p3 -> codex (4 steps).
        assert_eq!(fallback::steps_in(&hub.store, &base), 4);
        let mut actor = actor_with(base.clone(), hub.clone());
        let now = now_ms();
        let entries = vec!["e1".to_owned()];

        // Start turn on p1.
        actor.relay_turn(&Lane::main("b1"), &entries, "hello").await;
        assert_eq!(actor.cfg.backend, "claude");
        assert_eq!(actor.cfg.login_profile.as_deref(), Some("p1"));

        // p1 hits usage_limit_exceeded -> enters cooldown, rotates to p2 (same engine).
        let err_p1 = anyhow::anyhow!(codync_agent::acp::RpcError {
            code: -32603,
            message: "usage_limit_exceeded: quota exceeded, retry in 45s".into(),
            kind: None,
        });
        let r_p1 = fallback::reason::of(&err_p1).expect("usage limit recognized");
        assert_eq!(r_p1, Reason::UsageLimit);
        let login_p1 = Login::of(&hub.store, &actor.cfg);
        let rest_p1 = actor.rest_failed(r_p1, &login_p1, &err_p1, now).expect("p1 rests");
        assert_eq!(rest_p1.until, now + 45_000, "parsed resets_at respected");
        actor.relay.tried.push(fallback::login::of(&actor.cfg));
        actor.turn_entries.clone_from(&entries);
        actor.keep_turn();

        let step_next = actor.next_step(now).expect("p2 available");
        assert_eq!(step_next, 1);
        let prev = actor.cfg.clone();
        actor.switch_to(step_next).await;
        let line_id = actor.tell_switch(&prev, step_next, None).expect("switch notice");
        let line = hub.store.entry(&line_id).unwrap();
        assert_eq!(line.data["agentSwitch"]["fromProfile"], "p1");
        assert_eq!(line.data["agentSwitch"]["toProfile"], "p2");
        assert_eq!(line.data["agentSwitch"]["sameEngineRotation"], true);
        assert_eq!(actor.cfg.backend, "claude");
        assert_eq!(actor.cfg.login_profile.as_deref(), Some("p2"));

        // p2 hits HTTP 429 -> skips cooling p1, rotates to p3 (same engine).
        let err_p2 = anyhow::anyhow!(codync_agent::acp::RpcError {
            code: -32603,
            message: "HTTP 429 Too Many Requests, retry after 90s".into(),
            kind: None,
        });
        let r_p2 = fallback::reason::of(&err_p2).expect("429 recognized");
        assert_eq!(r_p2, Reason::RateLimited);
        let login_p2 = Login::of(&hub.store, &actor.cfg);
        let rest_p2 = actor.rest_failed(r_p2, &login_p2, &err_p2, now).expect("p2 rests");
        assert_eq!(rest_p2.until, now + 90_000);
        actor.relay.tried.push(fallback::login::of(&actor.cfg));

        let step_p3 = actor.next_step(now).expect("p3 available");
        assert_eq!(step_p3, 2);
        actor.switch_to(step_p3).await;
        assert_eq!(actor.cfg.login_profile.as_deref(), Some("p3"));

        // p3 hits quota exhaustion -> all same-engine profiles exhausted -> degrades to cross-engine codex.
        let err_p3 = anyhow::anyhow!(codync_agent::acp::RpcError {
            code: -32603,
            message: "RESOURCE_EXHAUSTED: quota exceeded".into(),
            kind: None,
        });
        let r_p3 = fallback::reason::of(&err_p3).expect("quota recognized");
        assert_eq!(r_p3, Reason::UsageLimit);
        let login_p3 = Login::of(&hub.store, &actor.cfg);
        let rest_p3 = actor.rest_failed(r_p3, &login_p3, &err_p3, now).expect("p3 rests");
        assert_eq!(rest_p3.until, now + 60_000, "falls back to rotate.<bot>.cooldownMs");
        actor.relay.tried.push(fallback::login::of(&actor.cfg));

        let step_codex = actor.next_step(now).expect("codex fallback available");
        assert_eq!(step_codex, 3);
        let prev_p3 = actor.cfg.clone();
        actor.switch_to(step_codex).await;
        let degrade_line = hub.store.entry(&actor.tell_switch(&prev_p3, step_codex, None).unwrap()).unwrap();
        assert_eq!(degrade_line.data["agentSwitch"]["from"], "claude");
        assert_eq!(degrade_line.data["agentSwitch"]["to"], "codex");
        assert_eq!(degrade_line.data["agentSwitch"]["sameEngineRotation"], false);

        // Codex also fails -> chain completely exhausted -> failure notice carries chain_note + chainStatus.
        let login_codex = Login::of(&hub.store, &actor.cfg);
        actor.rest_failed(Reason::UsageLimit, &login_codex, &err_p3, now);
        actor.relay.tried.push(fallback::login::of(&actor.cfg));
        assert!(actor.next_step(now).is_none());
        actor.relay.exhausted = true;
        actor.failure_notice(&err_p3, "The agent failed", "error");
        let history = hub.store.history("b1", i64::MAX, 20).unwrap();
        let err_notice = history.iter().rfind(|e| e.data["style"] == "error").expect("error notice");
        let text = err_notice.data["text"].as_str().unwrap();
        assert!(text.contains("No agent in this bot's list could answer:"), "{text}");
        assert!(text.contains("Codex"), "{text}");
        let statuses = err_notice.data["chainStatus"].as_array().unwrap();
        assert_eq!(statuses.len(), 4);
        assert!(statuses.iter().all(|s| s["resting"] == true));
        assert_eq!(statuses[0]["sameEngine"], true);
        assert_eq!(statuses[3]["sameEngine"], false);

        // After p1's 45s cooldown expires (while p2=90s and p3=60s still cool), a new turn recovers to p1.
        let after_p1 = now + 50_000;
        let starting = fallback::starting(&hub.store, &base, after_p1);
        assert_eq!(starting.backend, "claude");
        assert_eq!(starting.login_profile.as_deref(), Some("p1"));
        assert!(rest::get(&hub.store, &fallback::login_in(&hub.store, &base, 1), after_p1).is_some());
        assert!(rest::get(&hub.store, &fallback::login_in(&hub.store, &base, 2), after_p1).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn infinite_loop_is_prevented_and_cooldowns_survive_restart() {
        let dir = std::env::temp_dir().join(format!("codync-bot-persist-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let entries = vec!["e-persist".to_owned()];
        let base: BotConfig;
        {
            let hub = test_hub(&dir, true);
            setup_signed_in_profiles(&hub.store, "antigravity", &["p1", "p2"]);
            let cfg: BotConfig = serde_json::from_value(json!({
                "id": "b2",
                "name": "B2",
                "backend": "antigravity",
                "loginProfile": "p1",
                "cwd": dir.to_string_lossy(),
                "fallbacks": []
            }))
            .unwrap();
            hub.store.save_bot(&cfg).unwrap();
            // Short 1s cooldown to verify relay.tried blocks looping even if cooldown expires mid-turn.
            hub.store
                .kv_set(
                    "rotate.b2",
                    &json!({"enabled": true, "profiles": ["p1", "p2"], "cooldownMs": 1000}).to_string(),
                )
                .unwrap();
            base = hub.store.bot("b2").unwrap().unwrap().config;

            let mut actor = actor_with(base.clone(), hub.clone());
            let now = now_ms();
            actor.relay_turn(&Lane::main("b2"), &entries, "go").await;

            // Fail p1 and record in relay.tried + rest.
            let err = anyhow::anyhow!(codync_agent::acp::RpcError {
                code: -32603,
                message: "quota exceeded".into(),
                kind: None,
            });
            let login_p1 = Login::of(&hub.store, &actor.cfg);
            actor.rest_failed(Reason::UsageLimit, &login_p1, &err, now);
            actor.relay.tried.push(fallback::login::of(&actor.cfg));
            actor.turn_entries.clone_from(&entries);
            actor.keep_turn();

            // Even 5 seconds later (after 1s cooldown expired!), next_step in the SAME turn must NOT revisit p1.
            let later = now + 5_000;
            assert!(rest::get(&hub.store, &fallback::login_in(&hub.store, &base, 0), later).is_none());
            assert_eq!(actor.next_step(later), Some(1), "moves to p2 instead of looping back to p1");

            actor.switch_to(1).await;
            let login_p2 = Login::of(&hub.store, &actor.cfg);
            actor.rest_failed(Reason::UsageLimit, &login_p2, &err, later);
            actor.relay.tried.push(fallback::login::of(&actor.cfg));
            actor.turn_entries.clone_from(&entries);
            actor.keep_turn();

            // p2 also failed -> exhausted (no cross-engine fallback) -> no next_step, addFallback + chainStatus set.
            assert_eq!(actor.next_step(later), None, "each profile tried at most once per turn");
            actor.relay.exhausted = true;
            actor.failure_notice(&err, "The agent failed", "error");
            let history = hub.store.history("b2", i64::MAX, 20).unwrap();
            let err_notice = history.iter().rfind(|e| e.data["style"] == "error").unwrap();
            assert_eq!(err_notice.data["addFallback"], true);
            assert_eq!(err_notice.data["chainStatus"].as_array().unwrap().len(), 2);
        }

        // Reopen file-backed Store & Hub (simulating host restart, zero SQLite DDL).
        let hub2 = test_hub(&dir, true);
        let resumed = resume_step(&hub2, &base);
        assert_eq!(resumed.login_profile.as_deref(), Some("p2"), "kept step persists across restart");
        let kept_tried = tried::kept(&hub2.store, "b2", &entries);
        assert_eq!(kept_tried.len(), 2, "tried logins survive restart for same turn entries");
        assert!(
            rest::get(&hub2.store, &fallback::login_in(&hub2.store, &base, 1), now_ms()).is_some(),
            "profile cooldown persists across restart"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    struct AgyStubEnv {
        dir: std::path::PathBuf,
        _search_path: codync_agent::backends::TestSearchPath,
    }

    #[cfg(unix)]
    impl Drop for AgyStubEnv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(unix)]
    async fn setup_agy_profiles(
        hub: &Hub,
        dir: &std::path::Path,
        behaviors: &[(&str, Vec<String>, &str)],
    ) -> (Vec<String>, AgyStubEnv) {
        use std::os::unix::fs::PermissionsExt as _;

        *hub.store.secret_key.locked() = Some(zeroize::Zeroizing::new(vec![7; 32]));
        std::fs::create_dir_all(dir).expect("create agy stub dir");
        let search_path = codync_agent::backends::TestSearchPath::set(dir.to_path_buf());

        let mut profile_ids = Vec::new();
        let mut behavior_map = serde_json::Map::new();
        for (slot_name, chunks, stop_reason) in behaviors {
            let created = crate::agent::login_profiles::add(
                &hub.store,
                "antigravity",
                crate::agent::login_profiles::Kind::ApiKey,
            )
            .await
            .expect("add api key login profile");
            let id = created["id"].as_str().expect("profile id").to_owned();
            let gemini_home = dir.join(format!("gemini-{slot_name}"));
            std::fs::create_dir_all(&gemini_home).expect("create gemini home");
            let vars = json!({ "GEMINI_HOME": gemini_home.to_string_lossy() });
            crate::agent::login_profiles::keys::set(&hub.store, &id, vars.as_object().expect("vars map"), &[])
                .await
                .expect("set profile vars");
            behavior_map.insert(id.clone(), json!({ "chunks": chunks, "stopReason": stop_reason }));
            profile_ids.push(id);
        }

        let behavior_path = dir.join("agy_behavior.json");
        std::fs::write(&behavior_path, Value::Object(behavior_map).to_string()).expect("write agy behavior");
        let script = dir.join("agy_stub.py");
        let body = format!(
            r#"import json, os, sys
behavior_file = {behavior_file:?}
with open(behavior_file, "r", encoding="utf-8") as f:
    behaviors = json.load(f)
profile = os.environ.get("CODYNC_AGENT_ACCOUNT", "")
def send(value):
    print(json.dumps({{"jsonrpc": "2.0", **value}}), flush=True)
for line in sys.stdin:
    msg = json.loads(line)
    method, rid = msg.get("method"), msg.get("id")
    if rid is None:
        continue
    if method == "initialize":
        send({{"id": rid, "result": {{
            "protocolVersion": 1,
            "agentCapabilities": {{
                "loadSession": True,
                "sessionCapabilities": {{"resume": {{}}, "close": {{}}, "load": {{}}, "list": {{}}}}
            }},
            "agentInfo": {{"name": "Antigravity ACP Server", "version": "1.5.25"}}
        }}}})
    elif method in ("session/new", "session/load", "session/resume"):
        send({{"id": rid, "result": {{"sessionId": "s1"}}}})
    elif method == "session/prompt":
        cfg = behaviors.get(profile, {{"chunks": ["ok"], "stopReason": "end_turn"}})
        for chunk in cfg["chunks"]:
            send({{"method": "session/update", "params": {{
                "sessionId": "s1",
                "update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": chunk}}}}
            }}}})
        send({{"id": rid, "result": {{"stopReason": cfg["stopReason"]}}}})
    else:
        send({{"id": rid, "result": {{}}}})
"#,
            behavior_file = behavior_path.display()
        );
        std::fs::write(&script, body).expect("write agy stub script");
        let agy = dir.join("agy");
        std::fs::write(
            &agy,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 1.5.25; exit 0; fi\nexec python3 -X utf8 -u '{}' \"$@\"\n",
                script.display()
            ),
        )
        .expect("write agy wrapper");
        for path in [&script, &agy] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod agy stub");
        }
        (profile_ids, AgyStubEnv { dir: dir.to_path_buf(), _search_path: search_path })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_end_turn_quota_warning_falls_back_to_backup_profile_with_reset_cooldown() {
        crate::agent::init_runtime();
        let dir = std::env::temp_dir().join(format!("codync-agy-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = test_hub(&dir, false);
        let warning_part1 = "\n";
        let warning_part2 = "⚠ Third-party quota reached. Please switch to Gemini models or upgrade your subscription to increase your limits. Resets in 7h30m50s.\n";
        let (profiles, _stub) = setup_agy_profiles(
            &hub,
            &dir,
            &[
                ("p1", vec![warning_part1.to_owned(), warning_part2.to_owned()], "end_turn"),
                ("p2", vec!["recovered on p2".to_owned()], "end_turn"),
                ("p3", vec!["recovered on p3".to_owned()], "end_turn"),
            ],
        )
        .await;
        let (p1, p2, p3) = (profiles[0].clone(), profiles[1].clone(), profiles[2].clone());

        // Verify fallback.cursor_end_error=off does NOT disable Antigravity quota detection.
        hub.store.kv_set("fallback.cursor_end_error", "off").unwrap();
        hub.store
            .kv_set(
                "rotate.b-agy",
                &json!({"enabled": true, "profiles": [p1, p2, p3], "cooldownMs": 60_000}).to_string(),
            )
            .unwrap();
        let base: BotConfig = serde_json::from_value(json!({
            "id": "b-agy",
            "name": "AgyBot",
            "backend": "antigravity",
            "loginProfile": p1,
            "cwd": dir.to_string_lossy(),
            "fallbacks": []
        }))
        .unwrap();
        hub.store.save_bot(&base).unwrap();
        let user_entry =
            hub.add_entry(&Lane::main("b-agy"), EntryKind::User, 1, &json!({"text": "hello"})).expect("user entry");

        let mut actor = actor_with(base.clone(), hub.clone());
        let (done_tx, mut done_rx) = mpsc::unbounded_channel();
        let before_ms = now_ms();
        actor
            .start_turn(Lane::main("b-agy"), std::slice::from_ref(&user_entry.id), "hello", false, &done_tx)
            .await
            .expect("turn 1 starts on p1");
        let done1 = tokio::time::timeout(std::time::Duration::from_secs(10), done_rx.recv())
            .await
            .expect("p1 done")
            .expect("done1 value");
        actor.on_turn_done(done1, &done_tx).await;
        let after_ms = now_ms();

        assert_eq!(actor.cfg.login_profile.as_deref(), Some(p2.as_str()), "switched from p1 to backup profile p2");
        let expected_delta = (7 * 3_600 + 30 * 60 + 50) * 1_000;
        let p1_login = fallback::login::key("antigravity", None, Some(&p1));
        let rest_p1 = rest::get(&hub.store, &p1_login, after_ms).expect("p1 entered cooldown");
        assert_eq!(rest_p1.reason, Reason::UsageLimit);
        assert!(
            rest_p1.until >= before_ms + expected_delta && rest_p1.until <= after_ms + expected_delta,
            "p1 cooldown {} should reflect 7h30m50s reset",
            rest_p1.until
        );

        let done2 = tokio::time::timeout(std::time::Duration::from_secs(10), done_rx.recv())
            .await
            .expect("p2 done")
            .expect("done2 value");
        actor.on_turn_done(done2, &done_tx).await;

        let history = hub.store.history("b-agy", i64::MAX, 50).unwrap();
        assert!(
            !history.iter().any(|e| {
                e.kind == EntryKind::Agent.as_str()
                    && e.data["final"] == true
                    && e.data["text"].as_str().is_some_and(|t| t.contains("Third-party quota reached"))
            }),
            "quota warning must never be finalized as an agent reply: {history:?}"
        );
        assert!(
            history.iter().any(|e| {
                e.kind == EntryKind::Agent.as_str() && e.data["final"] == true && e.data["text"] == "recovered on p2"
            }),
            "backup profile reply must be finalized: {history:?}"
        );

        if let Some(conn) = actor.conn.take() {
            conn.acp.kill().await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_thread_request_quota_warning_rotates_via_owner_pool_and_handles_exhaustion() {
        crate::agent::init_runtime();
        let dir = std::env::temp_dir().join(format!("codync-agy-thread-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = test_hub(&dir, false);
        let individual = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 3h41m52s.\n";
        let (profiles, _stub) = setup_agy_profiles(
            &hub,
            &dir,
            &[
                ("p1", vec![individual.to_owned()], "end_turn"),
                ("p2", vec!["thread request answered on p2".to_owned()], "end_turn"),
            ],
        )
        .await;
        let (p1, p2) = (profiles[0].clone(), profiles[1].clone());

        let owner: BotConfig = serde_json::from_value(json!({
            "id": "b-owner",
            "name": "Owner",
            "backend": "antigravity",
            "loginProfile": p1,
            "cwd": dir.to_string_lossy(),
            "fallbacks": []
        }))
        .unwrap();
        hub.store.save_bot(&owner).unwrap();
        hub.store
            .kv_set("rotate.b-owner", &json!({"enabled": true, "profiles": [p1, p2], "cooldownMs": 60_000}).to_string())
            .unwrap();

        let thread_cfg: BotConfig = serde_json::from_value(json!({
            "id": "thread-req-1",
            "name": "ThreadReq",
            "threadOf": "b-owner",
            "backend": "antigravity",
            "loginProfile": p1,
            "cwd": dir.to_string_lossy(),
            "fallbacks": []
        }))
        .unwrap();
        hub.store.save_bot(&thread_cfg).unwrap();

        // Part A: BotRequest on a thread rotates from p1 to p2 via owner's rotate.b-owner pool.
        let mut actor = actor_with(thread_cfg.clone(), hub.clone());
        actor.active_request =
            Some(crate::chat::team::BotRequest::test_request(&hub, "check quota", codync_network::Access::Allow));
        let (done_tx, mut done_rx) = mpsc::unbounded_channel();
        let before_ms = now_ms();
        actor
            .start_turn(Lane::main("thread-req-1"), &[], "check quota", false, &done_tx)
            .await
            .expect("thread turn starts on p1");
        let done1 = tokio::time::timeout(std::time::Duration::from_secs(10), done_rx.recv())
            .await
            .expect("p1 done")
            .expect("done1 value");
        actor.on_turn_done(done1, &done_tx).await;
        let after_ms = now_ms();

        assert_eq!(actor.cfg.login_profile.as_deref(), Some(p2.as_str()), "thread rotated to p2 via owner pool");
        assert!(actor.active_request.is_some(), "BotRequest must stay open while retrying on backup profile");
        let expected_delta = (3 * 3_600 + 41 * 60 + 52) * 1_000;
        let p1_login = fallback::login::key("antigravity", None, Some(&p1));
        let rest_p1 = rest::get(&hub.store, &p1_login, after_ms).expect("p1 entered cooldown");
        assert_eq!(rest_p1.reason, Reason::UsageLimit);
        assert!(rest_p1.until >= before_ms + expected_delta && rest_p1.until <= after_ms + expected_delta);

        let done2 = tokio::time::timeout(std::time::Duration::from_secs(10), done_rx.recv())
            .await
            .expect("p2 done")
            .expect("done2 value");
        actor.on_turn_done(done2, &done_tx).await;
        assert!(actor.active_request.is_none(), "BotRequest completed after p2 answered");
        if let Some(conn) = actor.conn.take() {
            conn.acp.kill().await;
        }

        // Part B: Exhaustion — when p2 also hits quota warning, no agent entry is finalized=true and error notice has chainStatus.
        let behavior_path = dir.join("agy_behavior.json");
        std::fs::write(
            &behavior_path,
            json!({
                p1.clone(): { "chunks": [individual], "stopReason": "end_turn" },
                p2.clone(): { "chunks": [individual], "stopReason": "end_turn" },
            })
            .to_string(),
        )
        .unwrap();
        rest::clear(&hub.store, &p1_login);
        rest::clear(&hub.store, &fallback::login::key("antigravity", None, Some(&p2)));

        let thread_exhaust: BotConfig = serde_json::from_value(json!({
            "id": "thread-req-2",
            "name": "ThreadExhaust",
            "threadOf": "b-owner",
            "backend": "antigravity",
            "loginProfile": p1,
            "cwd": dir.to_string_lossy(),
            "fallbacks": []
        }))
        .unwrap();
        hub.store.save_bot(&thread_exhaust).unwrap();
        let entry_exhaust = hub
            .add_entry(&Lane::main("thread-req-2"), EntryKind::User, 1, &json!({"text": "exhaust"}))
            .expect("exhaust entry");

        let mut actor_exhaust = actor_with(thread_exhaust, hub.clone());
        let (done_tx2, mut done_rx2) = mpsc::unbounded_channel();
        actor_exhaust
            .start_turn(Lane::main("thread-req-2"), &[entry_exhaust.id], "exhaust", false, &done_tx2)
            .await
            .expect("exhaust turn starts on p1");
        let ex1 = tokio::time::timeout(std::time::Duration::from_secs(10), done_rx2.recv())
            .await
            .expect("ex1 done")
            .expect("ex1 value");
        actor_exhaust.on_turn_done(ex1, &done_tx2).await;
        assert_eq!(actor_exhaust.cfg.login_profile.as_deref(), Some(p2.as_str()));

        let ex2 = tokio::time::timeout(std::time::Duration::from_secs(10), done_rx2.recv())
            .await
            .expect("ex2 done")
            .expect("ex2 value");
        actor_exhaust.on_turn_done(ex2, &done_tx2).await;

        let history2 = hub.store.history("thread-req-2", i64::MAX, 50).unwrap();
        assert!(
            !history2.iter().any(|e| e.kind == EntryKind::Agent.as_str() && e.data["final"] == true),
            "exhausted turn must not finalize any quota warning as an agent reply: {history2:?}"
        );
        let err_notice = history2
            .iter()
            .rfind(|e| e.kind == EntryKind::Notice.as_str() && e.data["style"] == "error")
            .expect("error notice on exhaustion");
        assert_eq!(err_notice.data["chainStatus"].as_array().map(Vec::len), Some(2));
        if let Some(conn) = actor_exhaust.conn.take() {
            conn.acp.kill().await;
        }
    }

    #[test]
    fn running_in_and_keep_settled_model_in_match_exact_step_key_on_same_login() {
        let dir = std::env::temp_dir().join(format!("codync-bug17a-key-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = test_hub(&dir, false);
        let base: BotConfig = serde_json::from_value(json!({
            "id": "b-same-login",
            "name": "B",
            "backend": "claude",
            "model": "opus",
            "modelOptions": {"effort": "high"},
            "fallbacks": [
                {"backend": "claude", "model": "sonnet", "modelOptions": {"effort": "low"}}
            ]
        }))
        .unwrap();
        let current = fallback::effective_in(&hub.store, &base, 1);
        assert_eq!(current.model.as_deref(), Some("sonnet"));

        // Non-model edit preserves Step 1's sonnet instead of wrongly matching Step 0 by login.
        let mut updated = base.clone();
        updated.description = "new instructions".into();
        let kept = running_in(&hub.store, &updated, &current);
        assert_eq!(kept.model.as_deref(), Some("sonnet"), "must stay on Step 1");
        assert_eq!(kept.description, "new instructions");

        // Changing Step 1's own model on the same login must not keep the stale settled model/options.
        let mut step1_changed = base.clone();
        step1_changed.fallbacks[0].model = Some("haiku".into());
        step1_changed.fallbacks[0].model_options.clear();
        let mut next = running_in(&hub.store, &step1_changed, &current);
        keep_settled_model_in(&hub.store, &base, &step1_changed, &current, &mut next);
        assert_eq!(next.model.as_deref(), Some("opus"), "removed step model must not stay pinned");
        assert_eq!(next.model_options.get("effort").map(String::as_str), Some("high"));

        // Changing Step 0's model on same login leaves Step 1's options untouched when Step 1 is active.
        let mut step0_changed = base.clone();
        step0_changed.model = Some("opus-next".into());
        step0_changed.model_options.clear();
        let mut next2 = running_in(&hub.store, &step0_changed, &current);
        keep_settled_model_in(&hub.store, &base, &step0_changed, &current, &mut next2);
        assert_eq!(next2.model.as_deref(), Some("sonnet"));
        assert_eq!(next2.model_options.get("effort").map(String::as_str), Some("low"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
