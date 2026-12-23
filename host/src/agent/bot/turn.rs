//! Starting a turn and wrapping it up: final reply, notices, the reply to a requesting bot or room, alerts and memory.

use super::background_work::Left;
use super::fallback::History;
use super::held::Held;
use super::{Actor, Conn, Done, HandoffToken, HostTurn, Instructions, NoticeStyle, Queued, Reacted, Seg, SegKind};
use crate::analytics::{self, TurboTurn, TurnEnd, TurnOutcome, TurnSource};
use crate::chat::work::{self, Failure, Outcome, Source};
use crate::chat::{
    context::{self, Missing, Snapshot},
    handoff, memory,
};
use crate::hub::BotStatus;
use crate::prompt::{Element, NoteKind, Tag, note};
use crate::remote::push::{self, AlertKind, AlertSource};
use crate::store::{BotConfig, Entry, EntryKind, Lane, now_ms};
use anyhow::{Result, anyhow};
use codync_agent::acp::{self, Incoming, StopReason};
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc;

/// Leads a `<bot_profile>` sent again after a compaction, so the agent drops an older copy it may still hold.
const PROFILE_AGAIN: &str = "Your context was summarized. This is your profile and memory again; it replaces any earlier bot profile in this conversation.";

#[derive(Debug)]
struct PromptCompletionError {
    accepted: bool,
    source: anyhow::Error,
}

impl std::fmt::Display for PromptCompletionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.source.fmt(f)
    }
}

impl std::error::Error for PromptCompletionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

fn prompt_completion(response: Result<Value>) -> Result<Value> {
    match response {
        Ok(value) if value.is_object() && value["stopReason"].as_str().is_some() => {
            acp::codebuddy::prompt_result(value)
                .map_err(|source| PromptCompletionError { accepted: true, source }.into())
        }
        Ok(_) => {
            Err(PromptCompletionError { accepted: false, source: anyhow!("invalid ACP session/prompt result") }.into())
        }
        Err(source) => Err(PromptCompletionError { accepted: false, source }.into()),
    }
}

pub(super) fn prompt_was_accepted(done: &Done) -> bool {
    done.is_ok()
        || done.as_ref().err().is_some_and(|error| {
            error.chain().find_map(|cause| cause.downcast_ref::<PromptCompletionError>()).is_some_and(|e| e.accepted)
        })
}

/// An abandoned prompt cannot confirm delivery even if the agent accepts it later: mark the taken card uncertain and
/// keep the old durable pointer. The provisional session stays with the turn so cleanup won't close the old one.
fn settle_abandoned(hub: &crate::hub::Hub, bot: &str, card: &str) {
    if let Err(error) = handoff::mark_unverified(hub, bot, card) {
        tracing::error!(bot = %bot, error = format!("{error:#}"), "couldn't persist uncertain handoff delivery");
    }
}

impl Actor {
    /// Settles only the prompt identified by `token`; a stale response from a dropped handoff is ignored.
    pub(super) fn settle_accepted_handoff(&mut self, token: &HandoffToken, accepted: bool) {
        let Some(card) = self.handoff_card.clone() else { return };
        if card != token.card || self.pending_session.as_deref() != Some(token.session.as_str()) {
            // The prompt belongs to a handoff that was already dropped (NewSession, cancel, fallback). It was marked
            // NeedsVerification then; a late answer must never settle the card another turn has since taken.
            return;
        }
        self.handoff_card = None;
        let pending = self.pending_session.take();
        self.handoff = None;
        if accepted && let Some(sid) = pending.as_deref() {
            match handoff::mark_sent(&self.hub, &self.cfg.id, &card, sid) {
                Ok(()) => {
                    self.session_id = Some(sid.to_owned());
                    return;
                }
                Err(error) => {
                    tracing::error!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't atomically confirm handoff delivery");
                }
            }
        }
        if let Err(error) = handoff::mark_unverified(&self.hub, &self.cfg.id, &card) {
            tracing::error!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't persist uncertain handoff delivery");
        }
        // Keep turn_session on the provisional session so failure cleanup never closes the still-authoritative old one.
    }

    /// A turn was abandoned before the prompt acceptance boundary. It must not be replayed or replace the durable
    /// main-session pointer; its provisional in-memory session stays with the turn so cleanup won't close the old one.
    pub(super) fn abandon_taken_handoff(&mut self) {
        let Some(card) = self.handoff_card.take() else { return };
        self.pending_session.take();
        settle_abandoned(&self.hub, &self.cfg.id, &card);
        self.handoff = None;
    }

    /// This session's frozen instructions (reads memory files when re-rendering).
    pub(super) async fn snapshot(&self, session: &str) -> Result<Snapshot> {
        let (hub, cfg, session) = (self.hub.clone(), self.cfg.clone(), session.to_owned());
        tokio::task::spawn_blocking(move || context::resolve(&hub.store, &cfg, &session)).await?
    }

    /// The prompt for `text` in session `sid`: what the agent should hear first (its profile, a handoff, a memory
    /// change) and after (a profile update, how to share files).
    async fn compose(&mut self, sid: &str, text: &str) -> Result<String> {
        // An agent on its own (`BotConfig::plain`) hears the user's words alone, after what a new session carries in
        // (a recap after a switch of model or agent).
        if self.cfg.plain {
            self.session_fresh = false;
            return Ok(match self.relay.carried.take() {
                Some(carried) => format!("{carried}\n\n{text}"),
                None => text.to_owned(),
            });
        }
        let instructions = self.conn.as_ref().map_or(Instructions::FirstMessage, Conn::instructions);
        let mut snapshot = self.snapshot(sid).await?;
        // A thread's instructions are its own (`context::render`): most reminders are for a bot's own sessions.
        let own_chat = self.in_own_chat() && self.active_workflow.is_none() && !self.cfg.is_thread();
        let known = codync_agent::backends::harness(&self.cfg.backend).is_some();
        let (missing, reminders) = reminders(&snapshot.system, &snapshot.told, own_chat, known);
        let mut prompt = text.to_owned();
        // The user's handoff first, then what the fallback chain carries in.
        for first in [self.relay.carried.take(), self.handoff.take()].into_iter().flatten() {
            prompt = format!("{first}\n\n{prompt}");
        }
        if snapshot.unprompted
            && let Some(note) = self.fork_note(sid)
        {
            prompt = format!("{note}\n\n{prompt}");
        }
        // A compaction may have dropped the profile the session's first message carried.
        let resend = instructions == Instructions::FirstMessage && self.profile_resend.remove(sid);
        if snapshot.unprompted || resend {
            // The instructions reaching the agent now hold memory as it was when they were rendered.
            memory::opened(&self.hub.store, self.cfg.owner(), sid, &snapshot.memory)?;
        }
        // A thread on a handed-out task holds neither memory nor who the bot is in its instructions, so no change to
        // them is news.
        let as_bot = context::as_bot(&self.cfg, &self.task_source);
        if as_bot && let Some(due) = memory::change_notice(&self.hub.store, &self.cfg.as_owner(), sid) {
            if let Some(text) = due.text {
                prompt = format!("{text}\n\n{prompt}");
            }
            if let Some(notice) = due.notice {
                analytics::memory_notice(&self.hub, notice);
            }
            self.turn_memory_revision = due.revision;
        }
        // A prompt that failed may never have reached the agent: the instructions stay owed until one succeeds.
        self.session_fresh = false;
        if snapshot.unprompted {
            self.first_prompt = Some(snapshot.clone());
        }
        if snapshot.unprompted && instructions == Instructions::FirstMessage {
            let profile = Element::new(Tag::BotProfile).rendered(&snapshot.system);
            prompt = format!("{profile}\n\n{prompt}");
        } else if resend {
            context::mark_announced(&self.hub.store, self.cfg.owner(), &snapshot, snapshot.system_identity.clone())?;
            snapshot.announced = snapshot.system_identity.clone();
            let profile = Element::new(Tag::BotProfile).ours(PROFILE_AGAIN).rendered(&snapshot.system);
            prompt = format!("{profile}\n\n{prompt}");
        }
        self.turn_reminders = missing.len();
        if !missing.is_empty() {
            self.told = Some((snapshot.clone(), missing));
        }
        if as_bot && let Some((update, identity)) = context::profile_update(&self.hub.store, &snapshot, &self.cfg) {
            if let Some(update) = update {
                prompt = format!("{prompt}\n\n{update}");
            }
            self.announce = Some((snapshot, identity));
        }
        for reminder in reminders {
            prompt = format!("{prompt}\n\n{reminder}");
        }
        if own_chat
            && known
            && let Some(news) = crate::chat::team::conversation::take_news(&self.hub.store, &self.cfg.id)
        {
            prompt = format!("{news}\n\n{prompt}");
        }
        // Its box, so it can say what it is doing and place more work without asking. Where `EACH_TURN` goes: a
        // custom command gets the message as written.
        if own_chat
            && known
            && let Some(lines) = work::lines(&self.hub, &self.cfg, "Your")
        {
            // Task titles are the bot's words: the box goes in as outside words.
            prompt = format!("{prompt}\n\n{}", NoteKind::EventBox.element().data(&lines));
        }
        Ok(prompt)
    }

    /// The turn beginning works on the bot's task (`work::source_of`): a thread's turn under its ceiling and, for a
    /// routine run, by its time limit from now.
    pub(super) fn begin_task_source(&mut self) {
        self.task_source = work::source_of(&self.hub.store, &self.cfg);
        if self.cfg.is_thread() {
            if self.hold_to_ceiling() {
                analytics::app_thread_held_to_ask(&self.hub, &self.cfg.backend);
            }
            // A run worked as a thread: its session's setup ends by the routine's time limit too, where the box's
            // timer (`work::sources::watch`) only reaches a turn that began. Any other task has none.
            self.routine_deadline = match &self.task_source {
                Source::Routine { run, .. } => Some(Instant::now() + self.hub.routines.timeout(run)),
                _ => None,
            };
        }
    }

    /// Holds an app's thread to its ceiling (`work::ceiling_of`) combined with the level of the messages this turn
    /// handles (`self.turn_carried`), for the agent and folder it has now; whether it was held to Ask for want of the
    /// sandbox. A group chat's ceiling is its room turn's (another computer's request), set as the queue took the
    /// turn: not overwritten here.
    pub(super) fn hold_to_ceiling(&self) -> bool {
        if !self.cfg.is_thread() || self.cfg.is_group_chat() {
            return false;
        }
        let (own, held_to_ask) = work::ceiling_of(&self.hub, &self.cfg);
        let entries = self.turn_carried.unwrap_or(crate::chat::team::Hold::FREE);
        let hold = work::level::for_thread(own, entries);
        self.hub.ceilings.hold(&self.cfg.id, hold);
        held_to_ask
    }

    /// Computes the hold required by `entry_ids` on this thread (`Hold::FREE` for non-threads or group chats).
    pub(super) fn entries_hold(&self, entry_ids: &[String]) -> crate::chat::team::Hold {
        if !self.cfg.is_thread() || self.cfg.is_group_chat() {
            return crate::chat::team::Hold::FREE;
        }
        let by = work::external::of_thread(&self.hub.store, &self.cfg);
        let entries: Vec<Entry> = entry_ids.iter().filter_map(|id| self.hub.store.entry(id)).collect();
        work::level::hold(by.as_ref(), entries.iter().map(|e| &e.data))
    }

    /// Starts a turn in `lane` for the given user entries (none for a hidden turn).
    pub(super) async fn start_turn(
        &mut self,
        lane: Lane,
        entry_ids: &[String],
        text: &str,
        hidden: bool,
        done_tx: &mpsc::UnboundedSender<Done>,
    ) -> Result<()> {
        if !entry_ids.is_empty() && self.cfg.is_thread() && !self.cfg.is_group_chat() {
            self.turn_carried = Some(self.entries_hold(entry_ids));
        }
        // Resolve the turn's final working directory (gone-folder recovery / git worktree creation) before
        // `begin_task_source` (sandbox ceiling) and permit classification so worktrees are never misclassified as
        // `SharedFolder` and non-contended threads start directly without flashing `"Queued"`.
        self.leave_gone_folder().await;
        // A new thread that works beside another in one repository does so in a worktree of its own.
        let prompt_text = self.enter_worktree(text).await;
        self.begin_task_source();
        // Every entry point reaches here after setting this turn's ceiling: a Turbo process left over from a freer
        // turn must not answer it. This covers threads, routines, follow-ups and user messages as well as requests.
        self.enforce_turn_turbo_boundary().await;
        let turn = entry_ids.last().and_then(|id| self.hub.store.entry(id)).map_or_else(
            // A resumed turn (hidden) carries on in the one that was cut off.
            || self.hub.store.max_turn(&lane.chat) + i64::from(!hidden && self.source() != TurnSource::User),
            |e| e.turn,
        );
        for id in entry_ids {
            // Bot-message notices belong to `chat::team`; writing them here would race its final status.
            if let Some(mut e) = self.hub.store.entry(id).filter(|e| e.kind == EntryKind::User.as_str()) {
                e.data["status"] = json!(crate::chat::team::RequestStatus::Sent);
                self.hub.set_entry(id, &e.data);
            }
        }
        self.lane = lane.clone();
        self.turn = Some(turn);
        // Only the user's own words feed memory: not another bot's, a room's or a routine's.
        let from_user = !hidden && self.source() == TurnSource::User;
        // A group chat's dreaming is its bot's: the user's words in the room reach it (`Cmd::Dream`).
        self.turn_text = if from_user { Some(text.to_owned()) } else { self.room_words() };
        self.turn_entries = if from_user { entry_ids.to_vec() } else { Vec::new() };
        self.turn_all_entries = entry_ids.to_vec();
        // A room turn answers the user's message in the room; another turn, the messages it was given.
        let answered = self.active_group.as_ref().map_or(self.turn_entries.as_slice(), |g| g.answers.as_slice());
        let opens = self.prompt_call.take().filter(|call| crate::chat::calls::is_live(&self.hub.store, call));
        self.turn_call = crate::chat::calls::of_turn(&self.hub.store, answered).or(opens);
        self.reset_turn_state();
        work::thread_turn_starts(&self.hub, &self.cfg, entry_ids);
        let conv_req = self
            .active_group
            .as_ref()
            .filter(|g| g.asked.kind == crate::chat::group::TurnKind::Request)
            .and_then(|g| g.asked.request.as_deref().map(|id| (id.to_owned(), g.asked.access, g.asked.hops)));
        let hops = self.reply_hops.or_else(|| self.active_group.as_ref().map(|g| g.asked.hops)).unwrap_or(0);
        let team_turn = if self.in_request() || conv_req.is_some() {
            crate::chat::team::Turn::Request
        } else {
            crate::chat::team::Turn::Chat(hops)
        };
        self.hub.team.start_turn(&self.cfg.id, team_turn);
        if let Some(req) = &self.active_request {
            if let Some(relay) = req.relay().cloned() {
                self.hub.team.set_active_relay(&self.cfg.id, req.request_id(), req.hops(), relay);
            }
            work::request_wait::begin_turn(&self.hub, &self.cfg.id, self.cfg.owner(), req.request_id(), req.access());
        } else if matches!(self.task_source, Source::Request { .. })
            && let Some((request_id, _task_id, access, hops, relay)) = work::request_for_thread(&self.hub, &self.cfg)
        {
            if let Some(relay) = relay {
                self.hub.team.set_active_relay(&self.cfg.id, &request_id, hops, relay);
            }
            work::request_wait::begin_turn(&self.hub, &self.cfg.id, self.cfg.owner(), &request_id, access);
        } else if let Some((req_id, access, hops)) = conv_req {
            if let Some(relay) = self.hub.team.relay_for(&req_id) {
                self.hub.team.set_active_relay(&self.cfg.id, &req_id, hops, relay);
            }
            work::request_wait::begin_turn(&self.hub, &self.cfg.id, self.cfg.owner(), &req_id, access);
        }
        let starting_activity = match (self.compacting.is_some(), hidden) {
            (true, _) => "Summarizing the earlier conversation…",
            (false, true) => "Picking up where it left off…",
            (false, false) => "Starting…",
        };
        let needs_permit = self.active_group.is_none() && self.turn_permit.is_none();
        if needs_permit && let Some(permit) = self.try_acquire_turn_permit_now()? {
            self.turn_permit = Some(permit);
        }
        let has_permit = !needs_permit || self.turn_permit.is_some();
        // A message the host wrote in the user's place (`from: host`) isn't the user asking.
        let typed = |id: &&String| self.hub.store.entry(id).is_some_and(|e| e.data["from"] != "host");
        let message = if from_user { entry_ids.iter().rev().find(typed).cloned() } else { None };
        self.hub.set_runtime(&self.id(), |r| {
            r.status = BotStatus::Working;
            r.activity = if has_permit { starting_activity } else { "Queued" }.into();
            r.started_at = Some(now_ms());
            r.turn_id = Some(turn);
            r.lane = Some(lane.clone());
            r.message = message;
        });

        if !has_permit {
            let permit = self.acquire_turn_permit().await?;
            self.turn_permit = Some(permit);
            self.set_activity(starting_activity);
        }
        let before_login = (self.cfg.backend.clone(), self.cfg.login_profile.clone());
        if hidden {
            self.hidden_turn();
        } else {
            self.relay_turn(&lane, entry_ids, text).await;
            if self.cfg.is_thread()
                && !self.cfg.is_group_chat()
                && (&self.cfg.backend, &self.cfg.login_profile) != (&before_login.0, &before_login.1)
            {
                let _ = self.hold_to_ceiling();
            }
        }
        // A reply turn is marked only once its prompt is out and its replies are relayed (`queue`): a restart before
        // that sends them again from their notices, and resuming as well would hand them over twice.
        self.set_inflight(self.resumes() && self.reply_hops.is_none());
        let text = &prompt_text;
        // Memory files changed since (in an editor, say) reach the opening or the next notice.
        let (hub, cfg) = (self.hub.clone(), self.cfg.as_owner());
        let _ = tokio::task::spawn_blocking(move || memory::files::scan(&hub, &cfg)).await;
        let slot = self.slot();
        self.ensure_turn_session(slot.as_deref()).await?;
        if !hidden {
            self.tell_moved();
        }
        let rebuilt = self.room_prompt_for_new_session();
        let text = rebuilt.as_deref().unwrap_or(text);
        self.note_detached().await;
        let (written, users) = self.written_to_thread(entry_ids);
        // A question of its bot's among them: the thread's next message answers it.
        work::reply::heard(&self.hub, &self.cfg, entry_ids);
        let session = self.turn_session.clone();
        self.hub.set_runtime(&self.id(), |r| r.session.clone_from(&session));
        if let Some(sid) = session {
            self.sync_mode(&sid).await?;
            self.mark_held(entry_ids);
            self.turn_turbo = self.conn.as_ref().is_some_and(|c| c.turbo);
            self.sync_fast_mode(&sid).await;
        }
        if hidden && self.session_fresh {
            // A new session must never silently repeat an interrupted turn, and has nothing to compact.
            self.compacting = None;
            self.raw_prompt = false;
            self.turn_over(Outcome::Failed(Failure::Restart, work::CUT_OFF.into()));
            self.turn = None;
            self.turn_permit = None;
            work::wake_waiting_bots(&self.hub);
            self.end_host_turn(false);
            self.set_inflight(false);
            self.hub.end_turn(&self.cfg.id);
            self.hub.set_runtime(&self.id(), |r| {
                r.status = BotStatus::Idle;
                r.activity = String::new();
                r.started_at = None;
                r.turn_id = None;
                r.lane = None;
                r.message = None;
                r.session = None;
            });
            return Ok(());
        }
        // Session-start chatter (banners, command lists) isn't part of the reply.
        // Some adapters (pi-acp) send it on a timer right after session/new.
        if self.session_fresh {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        // Requests that came in before this turn: a permission gets the answer it would have had a moment ago. Of the
        // chatter, what is about the agent (its commands, options) counts.
        while let Some(inc) = self.conn.as_mut().and_then(|c| c.rx.try_recv().ok()) {
            match inc {
                Incoming::Request(request) => self.answer_outside_turn(request).await,
                Incoming::Update(update) => {
                    self.on_session_wide(&update);
                }
                _ => {}
            }
        }
        let sid = self.turn_session.clone().ok_or_else(|| anyhow!("no session"))?;
        // The user's own `/command` for the agent goes as typed, so the agent runs it; what Codync would add waits
        // for the next message.
        let agent_command = from_user && self.active_group.is_none() && self.is_agent_command(text);
        let history = if agent_command {
            // The profile stays owed: the first message the agent hears that isn't a command carries it.
            self.session_fresh = false;
            analytics::agent_command_sent(&self.hub, &self.cfg.backend);
            History::Untold
        } else if !hidden {
            // So does a recap: a command goes without it, and it waits in `relay.recap` for the next message.
            self.carry_in()
        } else {
            History::Untold
        };
        let picked_up = self.hear_thread(&written, &users, history);
        let fresh_thread =
            written.is_empty() && self.session_fresh && self.cfg.is_thread() && history == History::Untold;
        // What its chat passed on reopened its task (`tell_thread`), in a session that isn't the one that did it.
        let told = self.told_to_thread(entry_ids);
        let resumed = (fresh_thread && told > 0)
            .then(|| work::picked_up(&self.hub.store, &self.cfg, work::Writer::Chat { told }))
            .flatten();
        // A task that goes on from another in this thread, in a session that isn't the one that did that work.
        let went_on = fresh_thread.then(|| work::went_on(&self.hub.store, &self.cfg)).flatten();
        // What the user wrote to a thread says so, after the work itself where the session doesn't hold it.
        let text = &if agent_command || self.cfg.plain {
            text.to_owned()
        } else if !written.is_empty() {
            work::in_thread(text, picked_up)
        } else if let Some(work) = resumed.or(went_on) {
            format!("{work}\n\n{text}")
        } else {
            text.to_owned()
        };
        let prompt = if std::mem::take(&mut self.raw_prompt) || agent_command {
            text.to_owned()
        } else {
            self.compose(&sid, text).await?
        };
        self.turn_context_bytes = prompt.len().saturating_sub(text.len());
        self.hub.set_runtime(&self.id(), |r| r.activity = "Thinking…".into());
        let acp = self.conn.as_ref().ok_or_else(|| anyhow!("agent not running"))?.acp.clone();
        let prompt = json!([{"type": "text", "text": prompt}]);
        let hook_ctx = crate::plugins::HookContext {
            bot_id: Some(self.cfg.owner().to_owned()),
            chat_id: Some(lane.chat.clone()),
            thread_id: self.cfg.is_thread().then(|| self.cfg.id.clone()),
            group_id: self.active_group.as_ref().map(|g| g.lane.chat.clone()),
            turn: self.turn,
            source: Some(format!("{:?}", self.source())),
            backend: Some(self.cfg.backend.clone()),
            message_len: Some(text.len()),
            reply_len: None,
            meta: json!({
                "hidden": hidden,
                "entryCount": entry_ids.len(),
                "isThread": self.cfg.is_thread(),
                "isRoom": self.cfg.is_group_chat(),
            }),
        };
        match self.hub.plugins.invoke_hook(Some(&self.hub), crate::plugins::EVENT_BEFORE_TURN, &hook_ctx).await {
            crate::plugins::HookVerdict::Fuse { reason } => return Err(anyhow!("turn blocked by plugin: {reason}")),
            other => crate::plugins::hooks::log_unsupported_verdict(crate::plugins::EVENT_BEFORE_TURN, &other),
        }
        // The bot's own folder is saved as it is, so what this turn changes there is a version of its own.
        if let Some(version) = self.versions.before(&self.hub, &self.cfg, text).await {
            self.note_version(&version);
        }
        // From here what changes in its memory folders is the bot's, however it changed them: a thread's too, as
        // its own turn's, in its own session. A thread only adds to memory, also in a turn the user's message to its
        // thread started: what the user wants forgotten, the bot does in the chat.
        let asked = self.hub.runtime(&self.cfg.id).message.filter(|_| !self.cfg.is_thread());
        memory::turns::begin_turn(&self.cfg, &sid, asked);
        self.turn_deadline = Some(Instant::now() + super::turn_timeout());
        // Written before this returns, so a Stop right after is sent after the prompt.
        let sent = SystemTime::now();
        let answer = match acp.session(&sid).prompt(prompt).await {
            Ok(answer) => answer,
            Err(error) => {
                self.abandon_taken_handoff();
                return Err(error);
            }
        };
        let token = self
            .handoff_card
            .as_deref()
            .zip(self.pending_session.as_deref())
            .map(|(card, session)| HandoffToken { card: card.to_owned(), session: session.to_owned() });
        self.prompt_id = Some(answer.id());
        self.prompt_sent = Some(sent);
        self.last_progress = Some(Instant::now());
        if let Some(turn) = self.active_group.as_mut()
            && let Err(error) = crate::chat::group::remember_context(&self.hub, turn)
        {
            tracing::warn!(error = format!("{error:#}"), "could not acknowledge room context");
        }
        if std::mem::take(&mut self.relay.handing_off) {
            self.handed_off(true);
        }
        if !self.turn_memory_revision.is_empty()
            && let Err(error) =
                memory::mark_announced(&self.hub.store, self.cfg.owner(), &sid, &self.turn_memory_revision)
        {
            tracing::warn!(error = format!("{error:#}"), "could not acknowledge memory update notice");
        }
        let done_tx = done_tx.clone();
        let handoff_tx = self.handoff_tx.clone();
        tokio::spawn(async move {
            let response = answer.response().await;
            let done = prompt_completion(response);
            if let (Some(tx), Some(token)) = (handoff_tx, token) {
                let _ = tx.send((token, prompt_was_accepted(&done)));
            }
            let _ = done_tx.send(done);
        });
        Ok(())
    }

    /// What was written to this thread among `entry_ids`, when it is a thread: the user's or an outside app's (not
    /// what the host wrote there, a task as the thread is told it), then the user's own of those (`work::users_words`),
    /// which alone its task's report quotes.
    fn written_to_thread(&self, entry_ids: &[String]) -> (Vec<String>, Vec<String>) {
        if !self.cfg.is_thread() {
            return (Vec::new(), Vec::new());
        }
        let entries: Vec<Entry> = entry_ids.iter().filter_map(|id| self.hub.store.entry(id)).collect();
        let written = entries.iter().filter(|e| e.data["from"] != "host").map(|e| work::written(&e.data)).collect();
        let users = entries.iter().filter(|e| work::users_words(&e.data)).map(|e| work::written(&e.data)).collect();
        (written, users)
    }

    /// How many of its task's kept words `entry_ids` are, of what the bot's chat passed on (`tell_thread`, not a
    /// question).
    fn told_to_thread(&self, entry_ids: &[String]) -> usize {
        let entries: Vec<_> = entry_ids.iter().filter_map(|id| self.hub.store.entry(id)).collect();
        work::Passed::kept(entries.iter().map(|e| &e.data))
    }

    /// A thread's turn for what the user wrote to its thread (`written`) begins: its task keeps their words for its
    /// report (once per turn, not again on a fallback retry). What goes before the message: the work itself, when the
    /// session that did it couldn't be picked up and this one is new — unless `carry_in` already carried the thread's
    /// history (`history`) or a rewind recap is owed.
    fn hear_thread(&mut self, written: &[String], users: &[String], history: History) -> Option<String> {
        if written.is_empty() {
            return None;
        }
        let fresh = self.session_fresh && !self.rewind_owed() && history == History::Untold;
        let picked_up =
            fresh.then(|| work::picked_up(&self.hub.store, &self.cfg, work::Writer::User { written })).flatten();
        if !self.relay.retrying_turn() && !users.is_empty() {
            work::heard(&self.hub, &self.cfg, users);
        }
        picked_up
    }

    /// A thread whose folder went (a worktree it removed, as the project's rules asked) works where its row says now
    /// (`work::thread::back_to_folder`): its agent starts again there, resuming its session where the agent can
    /// (`work::went_on` tells a new one what came before).
    async fn leave_gone_folder(&mut self) {
        if !self.cfg.is_thread() || tokio::fs::metadata(&self.cfg.cwd).await.is_ok_and(|meta| meta.is_dir()) {
            return;
        }
        let row = match self.hub.store.bot(&self.cfg.id) {
            Ok(row) => row,
            Err(error) => {
                tracing::warn!(thread = %self.cfg.id, error = format!("{error:#}"), "couldn't read a thread's folder");
                return;
            }
        };
        let Some(cwd) = row.map(|row| row.config.cwd).filter(|cwd| *cwd != self.cfg.cwd) else { return };
        self.work_in(&cwd);
        self.kill_agent().await;
    }

    /// This actor's agent works in `cwd` from its next start.
    fn work_in(&mut self, cwd: &str) {
        cwd.clone_into(&mut self.base.cwd);
        cwd.clone_into(&mut self.cfg.cwd);
    }

    /// A thread's first turn: when its task gets a git worktree (`work::worktree`), the thread works there from here,
    /// and `text` says so. Otherwise `text` as it is.
    async fn enter_worktree(&mut self, text: &str) -> String {
        if !self.cfg.is_thread() {
            return text.to_owned();
        }
        let Some(worktree) = work::enter_worktree(&self.hub, &self.cfg).await else { return text.to_owned() };
        self.work_in(&worktree.cwd);
        // Its row too: a host restart resumes it there, and its dev servers and artifacts start from it. Only its
        // folder: its bot's fallbacks may have reached the row meanwhile (`work::bot_changed`).
        let saved = {
            let _g = crate::LockExt::locked(&self.hub.emit_lock);
            self.hub.store.bot(&self.cfg.id).and_then(|row| {
                let row = row.map_or_else(|| self.base.clone(), |row| row.config);
                self.hub.store.save_bot(&BotConfig { cwd: worktree.cwd.clone(), ..row })
            })
        };
        if let Err(error) = saved {
            tracing::warn!(thread = %self.cfg.id, error = format!("{error:#}"), "couldn't save a thread's worktree folder");
        }
        format!("{text}\n\n{}", worktree.brief())
    }

    /// Clears what the last turn left for the one beginning: everything its end reads that no prompt sets.
    pub(super) fn reset_turn_state(&mut self) {
        self.prompt_id = None;
        self.prompt_sent = None;
        self.turn_deadline = None;
        self.turn_timed_out = false;
        self.last_progress = None;
        self.turn_silent_timed_out = false;
        self.transient_start_retries = 0;
        self.turn_turbo = false;
        self.turn_memory_revision.clear();
        self.told = None;
        self.turn_reminders = 0;
        self.turn_context_bytes = 0;
        self.announce = None;
        self.first_prompt = None;
        self.stop_requested = false;
        self.stopped_for_message = false;
        self.cancel_deadline = None;
        self.heard = Instant::now();
        self.exit_tail = None;
        self.agent_error = None;
        self.joined_failure = None;
        self.seg = Seg::None;
        self.tools.clear();
        self.plan_entry = None;
        self.last_text = None;
        self.turn_notes.clear();
        self.sent.clear();
        self.reacted = Reacted::No;
        self.joined = false;
        self.unheard.clear();
        self.files.summary = None;
        self.files.cancel();
        self.agent_text.clear();
        self.refusal_mentions_limit = false;
    }

    /// The running turn ended with `done`; `left`: what a thread's turn left running in the background
    /// ([`Self::left_running`]). Whether the thread's task goes on in this session: with that, or asked for its report
    /// ([`Held::Background`]).
    pub(super) fn finish_turn(&mut self, done: &Done, left: Option<&Left>) -> bool {
        if self.turn.is_none() {
            return false;
        }
        self.turn_deadline = None;
        // Read before the turn's end clears it: the cards it raised are the ones made since.
        let started_at = self.hub.runtime(&self.id()).started_at;
        // A compaction is no use of the session: the agent still stops on the clock of the last turn before it.
        let compaction = self.compacting.is_some();
        self.after_turn(done);
        self.forget_tried();
        self.versions.after(&self.hub);
        // The bot's own edits to its memory files, checked and shown in the chat it made them from.
        memory::turns::scan_after_turn(self.hub.clone(), &self.cfg);
        if !compaction
            && let (Some(conn), Some(sid)) = (self.conn.as_mut(), &self.turn_session)
            && let Some(used) = conn.loaded.get_mut(sid)
        {
            *used = Instant::now();
        }
        let cancelled = matches!(&done, Ok(v) if StopReason::of(v) == StopReason::Cancelled);
        if cancelled && !self.stop_requested {
            self.requeue_unheard();
        }
        let stopped = self.stop_requested || cancelled;
        self.close_attempt(stopped || done.is_err());
        let mut final_text = None;
        let grouped = self.active_group.is_some() || self.active_workflow.is_some();
        let delegated = self.active_request.is_some();
        let sent = std::mem::take(&mut self.sent);
        let reacted = std::mem::take(&mut self.reacted);
        if !sent.is_empty() {
            final_text = Some(sent.join("\n\n"));
        }
        // The bot talked through send_message, or a reaction (or one it held back) was its whole reply: what it wrote
        // stays in the trace. With a message that joined the turn, either may have answered only what came before it.
        if !self.joined && (!sent.is_empty() || !matches!(reacted, Reacted::No)) {
            self.last_text = None;
        }
        let mut suppressed_pass = false;
        let exact_reply = self.in_request()
            || self.active_workflow.is_some()
            || self.active_group.as_ref().is_some_and(|g| {
                matches!(
                    g.asked.kind,
                    crate::chat::group::TurnKind::Request | crate::chat::group::TurnKind::QuestionReply
                )
            });
        if let Some(id) = self.last_text.take().filter(|_| !stopped)
            && let Some(mut e) = self.hub.store.entry(&id)
        {
            let mut text = e.data["text"].as_str().map(str::to_owned);
            // Outside routines and exact-reply turns (bot requests, workflow steps, conversation requests),
            // an answer with a parting pass is shown without it.
            if !exact_reply
                && !self.in_routine()
                && let Some(kept) = text.as_deref().and_then(crate::chat::group::without_parting_pass)
            {
                e.data["text"] = kept.clone().into();
                self.hub.set_entry(&id, &e.data);
                text = Some(kept);
            }
            // A pass stays in the trace: neither a room nor the user sees it. A routine's pass may follow a line of
            // text and the run still says nothing. Exact-reply turns keep their payload verbatim.
            let pass: fn(&str) -> bool =
                if self.in_routine() { crate::chat::group::ends_in_pass } else { crate::chat::group::is_pass };
            if exact_reply || !text.as_deref().is_none_or(pass) {
                if !delegated {
                    e.data["final"] = true.into();
                    if !self.in_request() {
                        crate::chat::visuals::apply_to_entry_data(&mut e.data);
                        let ws_bot_id =
                            self.active_group.as_ref().map_or(self.cfg.id.as_str(), |g| g.lane.chat.as_str());
                        crate::chat::file_refs::apply_for_bot(&self.hub, ws_bot_id, &mut e.data);
                    }
                    self.hub.set_entry(&id, &e.data);
                }
                final_text = e.data["text"].as_str().map(str::to_owned).or(text);
            } else if text.is_some() {
                suppressed_pass = true;
            }
        }
        if final_text.is_none() {
            final_text = self.files.summary.take();
        }
        let stop_reason = match &done {
            Ok(v) => StopReason::of(v).as_str().to_owned(),
            Err(_) => "error".into(),
        };
        match (&done, stop_reason.as_str()) {
            (Err(e), _) if !self.stop_requested => {
                let tail = self.exit_tail.take().filter(|t| !t.is_empty());
                if !self.invite_sign_in(e) {
                    let detail = tail.map(|t| format!("\n\n{}", acp::truncate(&t, 1200))).unwrap_or_default();
                    self.failure_notice(e, &format!("The agent failed: {e}{detail}"), "error");
                }
            }
            // Stopped by Send now: the message going out next is what the user sees, not a line drawn under it (a
            // Stop or Remove since took it back).
            _ if self.stop_requested
                && self.stopped_for_message
                && self.queue.iter().any(|q| matches!(q, Queued::User { .. })) => {}
            // A stopped turn says so even when its agent still ended it normally: its reply is withheld above.
            (_, "cancelled") | (Err(_), _) => self.stop_notice("Stopped.", "cancelled"),
            (Ok(_), _) if self.stop_requested => self.stop_notice("Stopped.", "cancelled"),
            (_, "max_tokens") => self.stop_notice("The agent hit its output limit.", "max_tokens"),
            (_, "max_turn_requests") => {
                self.stop_notice("The agent hit its step limit for this turn.", "max_turn_requests");
            }
            (_, "refusal") => self.stop_notice("The agent declined to continue.", "refusal"),
            (Ok(_), "end_turn") if !stopped => crate::market::agent_sign_in::answered(&self.hub, &self.cfg),
            _ => {}
        }
        let failure = done.as_ref().err().filter(|_| !self.stop_requested);
        let failed = failure.is_some();
        self.report_turn(stopped, failure, &stop_reason);
        if done.is_ok() && stop_reason == "end_turn" {
            self.agent_answered();
        }
        if let Some(step) = self.active_workflow.clone() {
            let timed_out = self.routine_timed_out;
            let stopped_step = !timed_out && (stopped || self.stop_requested);
            let failed_step = timed_out || (!stopped_step && (failed || stop_reason != "end_turn"));
            let output = (!stopped_step && !failed_step).then(|| final_text.clone()).flatten();
            let error = if timed_out {
                Some("This step took too long".into())
            } else {
                failed_step.then(|| format!("The agent didn't finish ({stop_reason})"))
            };
            self.routine_deadline = None;
            self.routine_timed_out = false;
            self.active_workflow = None;
            let keep = self.hub.workflows.finish(&self.hub, &step, output.as_deref(), error.as_deref(), stopped_step);
            if !keep {
                let slot = crate::workflows::session_slot(&step);
                self.set_session(Some(&slot), None);
            }
        }
        if delegated {
            let has_children = work::request_wait::has_children_for_actor(&self.hub, &self.cfg.id);
            let reply = if stopped {
                Err(crate::chat::team::no_reply::stopped())
            } else if stop_reason != "end_turn" {
                Err(crate::chat::team::no_reply::did_not_finish(&stop_reason))
            } else if let Some(text) = final_text.clone().filter(|s| !s.trim().is_empty()) {
                Ok(text)
            } else if has_children {
                Ok(String::new())
            } else {
                Err(crate::chat::team::no_reply::no_text())
            };
            if let Some(request) = self.active_request.take() {
                work::request_wait::finish_or_park(
                    &self.hub,
                    &self.cfg.id,
                    Some(self.cfg.id.clone()),
                    request,
                    reply,
                    stopped,
                );
            }
        }
        self.complete_group(if stopped || failed || stop_reason != "end_turn" {
            Err(anyhow!("turn did not complete ({stop_reason})"))
        } else {
            Ok(final_text.clone())
        });
        self.turn_permit = None;
        let goes_on = self.end_task(|| {
            if stopped {
                Outcome::Stopped
            } else if let Some(error) = done.as_ref().err() {
                if work::reliability::suppress_agent_retry(error) {
                    Outcome::FailedPermanent(Failure::Agent, format!("its agent failed: {error}"))
                } else {
                    Outcome::Failed(Failure::Agent, format!("its agent failed: {error}"))
                }
            } else if stop_reason != "end_turn" {
                if matches!(stop_reason.as_str(), "cancelled" | "refusal") {
                    Outcome::FailedPermanent(Failure::EndedEarly, format!("it ended early ({stop_reason})"))
                } else {
                    Outcome::Failed(Failure::EndedEarly, format!("it ended early ({stop_reason})"))
                }
            } else if left.is_some() {
                Outcome::Waiting { text: final_text.clone() }
            } else {
                Outcome::Done(final_text.clone())
            }
        });
        // Its task goes on with what it left running: nothing is done yet.
        let waits = goes_on == Some(Held::Background);
        let prompt_turn = self.turn;
        if waits && let Some(Left::Detached(running)) = left {
            self.note_left_detached(running.clone());
        }
        self.turn = None;
        self.turn_carried = None;
        if self.cfg.is_thread() {
            tracing::info!(bot_id = %self.cfg.id, turn = ?prompt_turn, "thread prompt turn ended");
        }
        let bot_reply = self.reply_hops.is_some();
        self.reply_hops = None;
        let host_turn = self.end_host_turn(done.is_ok() && !stopped && stop_reason == "end_turn");
        self.set_inflight(false);
        // The message reached the agent: the profile update it carried is now known to it.
        if let (Ok(_), Some((snapshot, identity))) = (&done, self.announce.take())
            && let Err(error) = context::mark_announced(&self.hub.store, self.cfg.owner(), &snapshot, identity)
        {
            tracing::warn!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't record the profile update");
        }
        if let (Ok(_), Some((snapshot, missing))) = (&done, self.told.take())
            && let Err(error) = context::mark_told(&self.hub.store, self.cfg.owner(), &snapshot, &missing)
        {
            tracing::warn!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't record the paragraphs told");
        }
        if let (Ok(_), Some(sent)) = (&done, self.first_prompt.take())
            && let Err(error) = context::mark_prompted(&self.hub.store, self.cfg.owner(), &sent)
        {
            tracing::warn!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't record the delivered instructions");
        }
        if done.is_ok() {
            self.file_codex_session();
        }
        if let (Some(user), Some(agent), "end_turn") = (self.turn_text.take(), &final_text, stop_reason.as_str()) {
            let turn = crate::chat::naming::Turn { user, agent: agent.clone() };
            if self.cfg.is_group_chat() {
                let _ = self.hub.send_cmd(self.cfg.owner(), super::Cmd::Dream(turn));
            } else {
                let _ = self.dreamer.send(memory::DreamEvent::Turn(turn));
            }
        }
        // A card the turn left open still needs the user between turns.
        let needs = self.needs_after(goes_on.as_ref());
        // Waiting for the network needs no one: the thread reads as working on, with what it waits for.
        let waits_alone = goes_on == Some(Held::Network);
        self.hub.set_runtime(&self.id(), |r| {
            r.status = if waits_alone {
                BotStatus::Working
            } else if needs.is_some() {
                BotStatus::NeedsYou
            } else if failed {
                BotStatus::Failed
            } else {
                BotStatus::Idle
            };
            r.activity = needs.unwrap_or_default();
            r.started_at = None;
            r.turn_id = None;
            r.lane = None;
            r.message = None;
            r.session = None;
        });
        self.wait_for_sign_in(goes_on.as_ref());
        self.hub.end_turn(&self.cfg.id);
        work::wake_waiting_bots(&self.hub);
        // A room turn's news comes from the group once the room is done (see `group`).
        let more = self.queue.iter().any(|q| matches!(q, Queued::User { .. }));
        // It held back its only answer, a reaction: it said nothing, so there is nothing to tell either.
        let held_back = final_text.is_none() && matches!(reacted, Reacted::Refused);
        // A turn the host started, a bot-reply turn, or a direct pass (`(pass)` / `[PASS]`) that found nothing
        // worth saying stays silent without pushing a generic "Finished." alert.
        let passed = final_text.is_none() && (host_turn.is_some() || bot_reply || suppressed_pass);
        // Its card already said the user is needed, so the turn that asked doesn't also say it is done.
        if !self.stop_requested
            && !delegated
            && !grouped
            && host_turn.is_none_or(HostTurn::alerts)
            && let Some(kind) = turn_alert(failed, &stop_reason, more || held_back || passed)
        {
            let body = final_text.unwrap_or_else(|| match (kind, reacted) {
                (AlertKind::Done, Reacted::With(emoji)) => format!("Reacted {emoji} to your message"),
                (AlertKind::Done, _) => "Finished.".into(),
                _ => "The agent didn't finish.".into(),
            });
            let waiting = (kind == AlertKind::Done)
                .then(|| match goes_on {
                    Some(Held::Choice) => Some(WaitingCard::Alerted),
                    _ => self.card_waits(started_at),
                })
                .flatten();
            let (kind, source, body) = match waiting {
                Some(WaitingCard::Alerted) => {
                    analytics::alert_skipped(&self.hub, kind);
                    return waits;
                }
                // A login, app or key request sends no alert of its own: this one says the user is needed.
                Some(WaitingCard::Silent(asks)) => (AlertKind::NeedsInput, AlertSource::Card, asks),
                None => (kind, alert_source(host_turn), body),
            };
            push::notify(&self.hub, &self.cfg, None, &self.cfg.name, &body, kind, source, None);
        }
        waits
    }
}

impl Actor {
    fn take_pending_permit_cancel(&mut self) -> Option<super::PermitCancelKind> {
        use super::{Cmd, PermitCancelKind};
        if let Some(pos) = self.pending_cmds.iter().position(|cmd| matches!(cmd, Cmd::Shutdown)) {
            let _ = self.pending_cmds.remove(pos);
            self.shutting_down = true;
            self.stop_requested = true;
            return Some(PermitCancelKind::Shutdown);
        }
        let found = self.pending_cmds.iter().enumerate().find_map(|(idx, cmd)| match cmd {
            Cmd::Stop => Some((idx, PermitCancelKind::StopAll)),
            Cmd::CancelGroup { .. } if self.cfg.is_group_chat() => Some((idx, PermitCancelKind::StopAll)),
            Cmd::CancelGroup { chat } if self.active_group.as_ref().is_some_and(|g| g.lane.chat == *chat) => {
                Some((idx, PermitCancelKind::CurrentTurn))
            }
            Cmd::WorkflowStop { step_id } if self.active_workflow.as_deref() == Some(step_id.as_str()) => {
                Some((idx, PermitCancelKind::CurrentTurn))
            }
            Cmd::CancelRequest { request_id }
                if self.active_request.as_ref().is_some_and(|r| r.request_id() == *request_id) =>
            {
                Some((idx, PermitCancelKind::CurrentTurn))
            }
            _ => None,
        });
        if let Some((idx, kind)) = found {
            let _ = self.pending_cmds.remove(idx);
            self.stop_requested = true;
            return Some(kind);
        }
        None
    }

    fn try_acquire_turn_permit_now(&mut self) -> Result<Option<crate::concurrency::GovernorPermit>> {
        use super::{PermitCancelKind, PermitWaitCancelled};
        if self.shutting_down {
            return Err(anyhow!(PermitWaitCancelled(PermitCancelKind::Shutdown)));
        }
        if let Some(kind) = self.take_pending_permit_cancel() {
            return Err(anyhow!(PermitWaitCancelled(kind)));
        }
        let (priority, isolation) = self.turn_priority_and_isolation();
        Ok(self.hub.concurrency.try_acquire(priority, &isolation))
    }

    pub(super) async fn acquire_turn_permit(&mut self) -> Result<crate::concurrency::GovernorPermit> {
        use super::{Cmd, PermitCancelKind, PermitWaitCancelled};
        if let Some(permit) = self.try_acquire_turn_permit_now()? {
            return Ok(permit);
        }
        self.set_activity("Queued");
        let (priority, isolation) = self.turn_priority_and_isolation();
        let acquire_fut = self.hub.concurrency.acquire(priority, isolation);
        tokio::pin!(acquire_fut);
        let deadline = self.routine_deadline.map(tokio::time::Instant::from_std);
        loop {
            tokio::select! {
                biased;
                cmd = super::recv_cmd(&mut self.cmd_rx) => {
                    match cmd {
                        None | Some(Cmd::Shutdown) => {
                            self.shutting_down = true;
                            self.stop_requested = true;
                            return Err(anyhow!(PermitWaitCancelled(PermitCancelKind::Shutdown)));
                        }
                        Some(Cmd::Stop) => {
                            self.stop_requested = true;
                            return Err(anyhow!(PermitWaitCancelled(PermitCancelKind::StopAll)));
                        }
                        Some(Cmd::WorkflowStop { step_id }) => {
                            if self.active_workflow.as_deref() == Some(step_id.as_str()) {
                                self.stop_requested = true;
                                return Err(anyhow!(PermitWaitCancelled(PermitCancelKind::CurrentTurn)));
                            }
                            self.pending_cmds.push_back(Cmd::WorkflowStop { step_id });
                        }
                        Some(Cmd::CancelRequest { request_id }) => {
                            if self.active_request.as_ref().is_some_and(|r| r.request_id() == request_id) {
                                self.stop_requested = true;
                                return Err(anyhow!(PermitWaitCancelled(PermitCancelKind::CurrentTurn)));
                            }
                            self.pending_cmds.push_back(Cmd::CancelRequest { request_id });
                        }
                        Some(Cmd::CancelGroup { chat }) => {
                            if self.cfg.is_group_chat() {
                                self.stop_requested = true;
                                return Err(anyhow!(PermitWaitCancelled(PermitCancelKind::StopAll)));
                            }
                            if self.active_group.as_ref().is_some_and(|g| g.lane.chat == chat) {
                                self.stop_requested = true;
                                return Err(anyhow!(PermitWaitCancelled(PermitCancelKind::CurrentTurn)));
                            }
                            self.pending_cmds.push_back(Cmd::CancelGroup { chat });
                        }
                        Some(other) => {
                            self.pending_cmds.push_back(other);
                        }
                    }
                }
                permit = &mut acquire_fut => return Ok(permit),
                () = async {
                    if let Some(at) = deadline {
                        tokio::time::sleep_until(at).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    return Err(anyhow!(work::SetupTimedOut));
                }
            }
        }
    }

    fn turn_priority_and_isolation(&self) -> (crate::concurrency::Priority, crate::concurrency::WorkIsolation) {
        use crate::concurrency::{Priority, WorkIsolation};
        let priority = if self.in_routine() || self.active_workflow.is_some() {
            Priority::P3Routine
        } else if self.in_request() {
            Priority::P2CrossBot
        } else if self.cfg.is_thread() {
            if self.task_source.is_user() { Priority::P0Foreground } else { Priority::P1Interactive }
        } else if self.source() == TurnSource::User {
            Priority::P0Foreground
        } else {
            Priority::P1Interactive
        };
        let is_wt = work::is_worktree(&self.cfg.cwd);
        let managed_own = crate::agent::workspace::is_own_or_workflow_folder(&self.cfg, &self.cfg.cwd);
        // Main bot chat (non-thread, non-workflow) and group chat rooms never block on or hold a
        // directory lease so background threads cannot starve foreground user turns or ask_chat/reports.
        let chat_only = !self.cfg.in_box() && self.active_workflow.is_none();
        let isolation = if self.cfg.plan || self.active_group.is_some() || managed_own || chat_only {
            WorkIsolation::ReadOnlyOrChat
        } else {
            WorkIsolation::classify(Some(&self.cfg.cwd), is_wt, false)
        };
        (priority, isolation)
    }

    /// The card raised in the turn begun at `started_at` (ms) that still waits on the user, if any. A request card
    /// waits in the turn's own chat; a thread's choice waits in its bot's chat (`add_for_user`), where the bot's own
    /// turn must not take it for its own.
    fn card_waits(&self, started_at: Option<i64>) -> Option<WaitingCard> {
        let started_at = started_at?;
        let mark = work::mark(&self.hub.store, &self.cfg);
        let chats = std::iter::once((self.cfg.id.as_str(), None))
            .chain(mark.as_ref().map(|mark| (mark.bot.as_str(), Some(mark.thread()))));
        let mut silent = None;
        for (chat, thread) in chats {
            let cards = self.hub.store.waiting_cards(chat).unwrap_or_else(|error| {
                tracing::warn!(error = format!("{error:#}"), "couldn't read the chat's waiting cards");
                Vec::new()
            });
            let own = |c: &Entry| c.created_at >= started_at && c.data["thread"]["id"].as_str() == thread;
            for card in cards.into_iter().filter(own) {
                if card.data["decision"] == true {
                    return Some(WaitingCard::Alerted);
                }
                if !card.data["connectionRequest"].is_null() {
                    silent = Some(card.data["text"].as_str().unwrap_or_default().to_owned());
                }
            }
        }
        silent.map(WaitingCard::Silent)
    }

    /// Says why the running turn ended early; `stopReason` tells scripts (`codync-host send`) without the words.
    pub(super) fn stop_notice(&self, text: &str, reason: &str) {
        self.notice_data(json!({"text": text, "style": NoticeStyle::Info, "stopReason": reason}));
    }

    /// `stop_forced`, with what the turn was doing when its agent ignored the cancel.
    pub(super) fn report_stop_forced(&self) {
        let tools: Vec<Value> = self.tools.values().filter_map(|id| self.hub.store.entry(id)).map(|e| e.data).collect();
        let (tool, streaming) = activity(&tools, &self.seg);
        let silent = self.heard.elapsed().as_secs();
        analytics::stop_forced(&self.hub, &self.cfg.backend, self.adapter_name(), tool, streaming, silent);
    }

    /// Ends what an attempt left open: file shares, the last text, unanswered permission cards (they can't be
    /// answered after the turn) and tool calls the agent never closed out (they'd spin forever in the trace).
    pub(super) fn close_attempt(&mut self, failed: bool) {
        self.files.cancel();
        self.end_seg(false);
        self.expire_decisions(crate::chat::decision::Expiry::TurnEnded);
        self.expire_perms();
        for entry_id in self.tools.values() {
            if let Some(mut e) = self.hub.store.entry(entry_id)
                && tool_open(&e.data)
            {
                e.data["status"] = if failed { "failed" } else { "completed" }.into();
                self.hub.set_entry(entry_id, &e.data);
            }
        }
    }

    /// Expires the permission cards still unanswered: no one can answer them once their turn, or the actor, is
    /// gone, and a pending card would stay in its chat's badge (`Store::badge`).
    pub(super) fn expire_perms(&mut self) {
        // The agent would wait on a card no one can answer any more: its request, dropped, answers `cancelled`.
        for (id, _answer) in self.perms.drain() {
            if let Some(mut e) = self.hub.store.entry(&id) {
                e.data["status"] = "expired".into();
                self.hub.set_entry(&id, &e.data);
            }
        }
    }

    /// `turn_finished`, while the turn's start time is still in the runtime.
    pub(super) fn report_turn(&self, stopped: bool, failure: Option<&anyhow::Error>, stop_reason: &str) {
        let outcome = if stopped {
            TurnOutcome::Stopped
        } else if failure.is_some() {
            TurnOutcome::Failed
        } else if stop_reason == "end_turn" {
            TurnOutcome::Done
        } else {
            TurnOutcome::Incomplete
        };
        let started = self.hub.runtime(&self.id()).started_at.unwrap_or_else(now_ms);
        let ms = now_ms() - started;
        let (source, work) = (self.source(), self.task_source.kind());
        let (context_bytes, reminders) = (self.turn_context_bytes, self.turn_reminders);
        let refusal_mentions_limit = self.refusal_mentions_limit;
        let adapter = self.adapter_name();
        let turbo = if self.turn_turbo {
            TurboTurn::Active
        } else if !self.cfg.plan
            && codync_agent::turbo::is_mode(&self.cfg.backend, self.cfg.mode.as_deref())
            && self.cfg.command.as_deref().is_none_or(|c| c.trim().is_empty())
        {
            TurboTurn::Requested
        } else {
            TurboTurn::Off
        };
        let end = TurnEnd {
            outcome,
            stop_reason,
            failure,
            source,
            work,
            ms,
            context_bytes,
            reminders,
            refusal_mentions_limit,
            adapter,
            turbo,
        };
        analytics::turn_finished(&self.hub, &self.cfg, end);
    }

    /// A room turn that expected to go on in its session got a new one (a reload that failed, a new agent): its prompt
    /// is built again to read the room's recent lines, not only those since the member last spoke.
    fn room_prompt_for_new_session(&mut self) -> Option<String> {
        if !self.session_fresh {
            return None;
        }
        let owner = self.cfg.owner().to_owned();
        let turn = self.active_group.as_mut().filter(|g| !g.fresh)?;
        turn.fresh = true;
        // The turn still answers the message it began on: its call and memory were taken from it.
        let answers = turn.answers.clone();
        match crate::chat::group::refresh(&self.hub, turn, &owner) {
            Ok(()) => {
                turn.answers = answers;
                Some(turn.prompt.clone())
            }
            Err(error) => {
                tracing::warn!(bot = self.cfg.id, error = format!("{error:#}"), "couldn't rebuild a room prompt");
                None
            }
        }
    }

    /// In a group chat's room turn, what the user wrote in the room that the turn answers.
    pub(super) fn room_words(&self) -> Option<String> {
        let turn = self.active_group.as_ref().filter(|_| self.cfg.is_group_chat())?;
        let words: Vec<String> = turn
            .answers
            .iter()
            .filter_map(|id| self.hub.store.entry(id))
            .filter_map(|e| e.data["text"].as_str().map(str::to_owned))
            .collect();
        (!words.is_empty()).then(|| words.join("\n\n"))
    }

    /// The turn is a thread's whose task is a routine's run.
    pub(super) fn in_routine(&self) -> bool {
        matches!(self.task_source, Source::Routine { .. })
    }

    /// The turn is a thread's whose task is another bot's request, or an in-actor group-chat remote turn.
    pub(super) fn in_request(&self) -> bool {
        self.active_request.is_some() || matches!(self.task_source, Source::Request { .. })
    }

    /// The turn is the bot's own (a thread on the bot's own work counts): not a room's, a routine's run or another
    /// bot's request.
    pub(super) fn in_own_chat(&self) -> bool {
        self.active_group.is_none() && !self.in_routine()
    }

    /// What started the turn that is starting or running. A thread's turn is what its task came from.
    pub(super) fn source(&self) -> TurnSource {
        if self.in_routine() || self.active_workflow.is_some() {
            TurnSource::Routine
        } else if let Some(group) = &self.active_group {
            match group.asked.kind {
                crate::chat::group::TurnKind::Room | crate::chat::group::TurnKind::Mentioned => TurnSource::Group,
                // As the same turns in the bot's own chat.
                crate::chat::group::TurnKind::Report | crate::chat::group::TurnKind::Question => TurnSource::Host,
                crate::chat::group::TurnKind::Request
                | crate::chat::group::TurnKind::Reply
                | crate::chat::group::TurnKind::QuestionReply => TurnSource::Bot,
                crate::chat::group::TurnKind::FollowUp => TurnSource::FollowUp,
            }
        } else if self.reply_hops.is_some() {
            TurnSource::Bot
        } else {
            self.host_turn.map_or(TurnSource::User, HostTurn::source)
        }
    }
}

/// What a turn's prompt ends with, for a session whose frozen instructions are `system` and which was already
/// `told` some paragraphs they lack: the paragraphs still owed (returned too, to record once delivered), then, in the
/// bot's own chat with a harness Codync knows (`known`), [`work::EACH_TURN`] unless the whole box brief goes now.
fn reminders(system: &str, told: &[Missing], own_chat: bool, known: bool) -> (Vec<Missing>, Vec<String>) {
    let owed: Vec<Missing> = Missing::of(system, own_chat).into_iter().filter(|m| !told.contains(m)).collect();
    let mut texts: Vec<String> = owed.iter().map(|m| m.text()).collect();
    if own_chat && known && !owed.contains(&Missing::Work) {
        texts.push(note(NoteKind::EachTurn, work::EACH_TURN));
    }
    (owed, texts)
}

/// A card a turn left waiting on the user.
enum WaitingCard {
    /// A choice card: its own alert already went out.
    Alerted,
    /// A request card, which sends none: what it asks.
    Silent(String),
}

/// What a turn's end is news of, by who started it: a message of the user's (or work it led to), else the host.
const fn alert_source(host_turn: Option<HostTurn>) -> AlertSource {
    match host_turn {
        None | Some(HostTurn::Opening) => AlertSource::Reply,
        Some(HostTurn::TaskReport) => AlertSource::Report,
        Some(HostTurn::FollowUp) => AlertSource::FollowUp,
        Some(HostTurn::Watchdog) => AlertSource::Watchdog,
        Some(HostTurn::TaskAnswer) => AlertSource::Continuation,
        Some(HostTurn::WorkflowHandoff) => AlertSource::Workflow,
    }
}

/// A finished turn alerts once the user's work is done: not when it's `quiet` (their next message
/// is already queued, or it said nothing on purpose). A turn that ended short of `end_turn` always
/// reports the failure.
fn turn_alert(failed: bool, stop_reason: &str, quiet: bool) -> Option<AlertKind> {
    if failed || !matches!(stop_reason, "end_turn" | "cancelled") {
        return Some(AlertKind::Failed);
    }
    (stop_reason == "end_turn" && !quiet).then_some(AlertKind::Done)
}

/// A tool call the agent hasn't closed out yet.
fn tool_open(data: &Value) -> bool {
    matches!(data["status"].as_str(), Some("pending" | "in_progress"))
}

/// What a turn was doing: the kind of a tool call still open (given its tool entries' data), and what it was streaming.
fn activity<'a>(tools: &'a [Value], seg: &Seg) -> (Option<&'a str>, Option<SegKind>) {
    let tool = tools.iter().find(|data| tool_open(data)).map(|data| data["toolKind"].as_str().unwrap_or("other"));
    let streaming = match seg {
        Seg::Open { kind, .. } => Some(*kind),
        Seg::None => None,
    };
    (tool, streaming)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt;

    #[test]
    fn failed_acp_response_after_prompt_write_keeps_handoff_unverified_and_old_session() {
        let hub = crate::chat::calls::context::tests::hub();
        let cfg = crate::chat::calls::context::tests::bot("b-handoff-response-error", "TestBot", "/tmp");
        hub.store.save_bot(&cfg).expect("save bot");
        hub.store.set_session(&cfg.id, Some("old-session")).expect("save old session");
        hub.store
            .insert_entry(&Lane::main(&cfg.id), EntryKind::User, 1, &json!({"text": "ship the release"}))
            .expect("insert user request");
        let card = handoff::draft(&hub, &cfg, "old-session", handoff::Reason::Cold).expect("draft handoff");
        handoff::take(&hub, &cfg.id).expect("take handoff").expect("Ready handoff");

        let mut actor = super::super::fallback::tests::actor_with(cfg.clone(), hub.clone());
        actor.session_id = Some("old-session".into());
        actor.turn_session = Some("new-session".into());
        actor.pending_session = Some("new-session".into());
        actor.handoff_card = Some(card.id.clone());
        actor.handoff = Some("summary sent in the prompt".into());

        // `prompt()` returned an Answer (the request write succeeded), but its awaited JSON-RPC response failed.
        let token = HandoffToken { card: card.id.clone(), session: "new-session".into() };
        // The prompt error is not an accepted ACP response: the old pointer stays, and the card needs verification.
        let done = prompt_completion(Err(anyhow!("JSON-RPC prompt response rejected")));
        assert!(!prompt_was_accepted(&done));
        actor.settle_accepted_handoff(&token, prompt_was_accepted(&done));

        let entry = hub.store.entry(&card.id).expect("handoff card retained for verification");
        assert_eq!(entry.data["handoff"]["status"], json!(handoff::Status::Draft));
        assert_eq!(entry.data["handoff"]["delivery"], json!("needs_verification"));
        assert!(handoff::pending(&hub.store, &cfg.id).unwrap().is_none(), "uncertain handoff cannot replay");
        assert_eq!(hub.store.bot(&cfg.id).unwrap().unwrap().session_id.as_deref(), Some("old-session"));
        assert_eq!(actor.session_id.as_deref(), Some("old-session"));
        assert_eq!(
            actor.turn_session.as_deref(),
            Some("new-session"),
            "cleanup must not close the old authoritative session"
        );
        assert!(actor.pending_session.is_none());
        assert!(actor.handoff.is_none());
    }

    #[test]
    fn accepted_handoff_settles_its_card_and_pointer_and_an_unaccepted_one_does_not() {
        let hub = crate::chat::calls::context::tests::hub();
        let cfg = crate::chat::calls::context::tests::bot("b-handoff-accepted", "TestBot", "/tmp");
        hub.store.save_bot(&cfg).expect("save bot");
        hub.store.set_session(&cfg.id, Some("old-session")).expect("save old session");
        hub.store
            .insert_entry(&Lane::main(&cfg.id), EntryKind::User, 1, &json!({"text": "ship the release"}))
            .expect("insert user request");
        let card = handoff::draft(&hub, &cfg, "old-session", handoff::Reason::Cold).expect("draft handoff");
        handoff::take(&hub, &cfg.id).expect("take handoff").expect("Ready handoff");

        let mut actor = super::super::fallback::tests::actor_with(cfg.clone(), hub.clone());
        actor.session_id = Some("old-session".into());
        actor.turn_session = Some("new-session".into());
        actor.pending_session = Some("new-session".into());
        actor.handoff_card = Some(card.id.clone());
        actor.handoff = Some("summary sent in the prompt".into());
        let token = HandoffToken { card: card.id.clone(), session: "new-session".into() };

        let done = prompt_completion(Ok(json!({"stopReason": "end_turn"})));
        assert!(prompt_was_accepted(&done));
        actor.settle_accepted_handoff(&token, prompt_was_accepted(&done));
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["status"], json!(handoff::Status::Sent));
        assert_eq!(actor.session_id.as_deref(), Some("new-session"));
        assert!(actor.handoff_card.is_none() && actor.pending_session.is_none() && actor.handoff.is_none());
    }

    #[test]
    fn a_late_completion_from_a_dropped_handoff_cannot_settle_the_next_one() {
        let hub = crate::chat::calls::context::tests::hub();
        let cfg = crate::chat::calls::context::tests::bot("b-late-handoff", "TestBot", "/tmp");
        hub.store.save_bot(&cfg).expect("save bot");
        hub.store.set_session(&cfg.id, Some("old-session")).expect("save old session");
        hub.store
            .insert_entry(&Lane::main(&cfg.id), EntryKind::User, 1, &json!({"text": "ship the release"}))
            .expect("insert user request");

        // A was taken for a cancelled turn, then dropped on NewSession.
        let a = handoff::draft(&hub, &cfg, "old-session", handoff::Reason::Cold).expect("draft A");
        handoff::take(&hub, &cfg.id).expect("take A").expect("Ready A");
        let mut actor = super::super::fallback::tests::actor_with(cfg.clone(), hub.clone());
        actor.session_id = Some("old-session".into());
        actor.turn_session = Some("session-a".into());
        actor.pending_session = Some("session-a".into());
        actor.handoff_card = Some(a.id.clone());
        actor.handoff = Some("A".into());
        let token_a = HandoffToken { card: a.id.clone(), session: "session-a".into() };
        actor.drop_handoff();
        assert_eq!(hub.store.entry(&a.id).unwrap().data["handoff"]["delivery"], json!("needs_verification"));

        // The user explicitly keeps A, clearing the recovery record so a later rollover can draft B.
        handoff::call(&hub, "keepConversation", &json!({"entryId": a.id})).expect("keep A");
        assert!(handoff::kept(&hub, &cfg.id).unwrap(), "keeping clears the settled recovery record");

        // The user's next message takes B, whose provisional session is different.
        let b = handoff::draft(&hub, &cfg, "old-session", handoff::Reason::Cold).expect("draft B");
        handoff::take(&hub, &cfg.id).expect("take B").expect("Ready B");
        actor.turn_session = Some("session-b".into());
        actor.pending_session = Some("session-b".into());
        actor.handoff_card = Some(b.id.clone());
        actor.handoff = Some("B".into());

        let accepted_a = prompt_completion(Ok(json!({"stopReason": "end_turn"})));
        actor.settle_accepted_handoff(&token_a, prompt_was_accepted(&accepted_a));

        assert_eq!(hub.store.entry(&b.id).unwrap().data["handoff"]["status"], json!(handoff::Status::Draft));
        assert_eq!(hub.store.entry(&b.id).unwrap().data["handoff"]["delivery"], json!("in_flight"));
        assert_eq!(actor.session_id.as_deref(), Some("old-session"), "A's response must not switch the pointer");
        assert_eq!(actor.handoff_card.as_deref(), Some(b.id.as_str()), "B remains owned by its own prompt");
        assert_eq!(actor.pending_session.as_deref(), Some("session-b"));

        // B's own accepted response still settles it normally.
        let token_b = HandoffToken { card: b.id.clone(), session: "session-b".into() };
        let accepted_b = prompt_completion(Ok(json!({"stopReason": "end_turn"})));
        actor.settle_accepted_handoff(&token_b, prompt_was_accepted(&accepted_b));
        assert_eq!(hub.store.entry(&b.id).unwrap().data["handoff"]["status"], json!(handoff::Status::Sent));
        assert_eq!(actor.session_id.as_deref(), Some("session-b"));
    }

    #[test]
    fn a_failed_atomic_confirmation_leaves_the_pointer_old_and_marks_verification() {
        let hub = crate::chat::calls::context::tests::hub();
        let cfg = crate::chat::calls::context::tests::bot("b-handoff-confirm-fails", "TestBot", "/tmp");
        hub.store.save_bot(&cfg).expect("save bot");
        hub.store.set_session(&cfg.id, Some("old-session")).expect("save old session");
        hub.store
            .insert_entry(&Lane::main(&cfg.id), EntryKind::User, 1, &json!({"text": "ship the release"}))
            .expect("insert user request");
        let card = handoff::draft(&hub, &cfg, "old-session", handoff::Reason::Cold).expect("draft handoff");
        handoff::take(&hub, &cfg.id).expect("take handoff").expect("Ready handoff");
        // A different card in the record makes mark_sent refuse to confirm this accepted prompt.
        hub.store
            .kv_set(
                &format!("handoff.{}", cfg.id),
                &serde_json::to_string(&serde_json::json!({
                    "card": "another-card", "session": "old-session", "text": "summary",
                    "cardStatus": "draft", "delivery": "in_flight",
                }))
                .unwrap(),
            )
            .expect("replace recovery record");

        let mut actor = super::super::fallback::tests::actor_with(cfg.clone(), hub.clone());
        actor.session_id = Some("old-session".into());
        actor.turn_session = Some("new-session".into());
        actor.pending_session = Some("new-session".into());
        actor.handoff_card = Some(card.id.clone());
        let token = HandoffToken { card: card.id.clone(), session: "new-session".into() };
        let accepted = prompt_completion(Ok(json!({"stopReason": "end_turn"})));
        actor.settle_accepted_handoff(&token, prompt_was_accepted(&accepted));

        assert_eq!(hub.store.bot(&cfg.id).unwrap().unwrap().session_id.as_deref(), Some("old-session"));
        assert_eq!(actor.session_id.as_deref(), Some("old-session"));
        assert!(actor.handoff_card.is_none() && actor.pending_session.is_none());
    }

    #[test]
    fn malformed_prompt_results_are_not_accepted() {
        for result in [Value::Null, json!({}), json!({"stopReason": 42})] {
            let done = prompt_completion(Ok(result));
            assert!(done.is_err());
            assert!(!prompt_was_accepted(&done), "malformed prompt result must stay unconfirmed");
        }
        let valid = prompt_completion(Ok(json!({"stopReason": "end_turn"})));
        assert!(prompt_was_accepted(&valid));
    }

    #[tokio::test]
    async fn a_settlement_sent_before_completion_is_drained_before_the_turn_ends() {
        let hub = crate::chat::calls::context::tests::hub();
        let cfg = crate::chat::calls::context::tests::bot("b-drain-settlement", "TestBot", "/tmp");
        hub.store.save_bot(&cfg).expect("save bot");
        hub.store.set_session(&cfg.id, Some("old-session")).expect("save old session");
        hub.store
            .insert_entry(&Lane::main(&cfg.id), EntryKind::User, 1, &json!({"text": "ship the release"}))
            .expect("insert user request");
        let card = handoff::draft(&hub, &cfg, "old-session", handoff::Reason::Cold).expect("draft handoff");
        handoff::take(&hub, &cfg.id).expect("take handoff").expect("Ready handoff");

        let mut actor = super::super::fallback::tests::actor_with(cfg.clone(), hub.clone());
        actor.session_id = Some("old-session".into());
        actor.turn_session = Some("new-session".into());
        actor.pending_session = Some("new-session".into());
        actor.handoff_card = Some(card.id.clone());
        actor.handoff = Some("summary sent in the prompt".into());
        let token = HandoffToken { card: card.id.clone(), session: "new-session".into() };

        let (handoff_tx, mut handoff_rx) = mpsc::unbounded_channel();
        handoff_tx.send((token, true)).expect("send settlement before completion");

        // The done branch drains settlement before anything can start the next queued turn or fall back.
        actor.settle_pending_handoffs(&mut handoff_rx);
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["status"], json!(handoff::Status::Sent));
        assert_eq!(hub.store.bot(&cfg.id).unwrap().unwrap().session_id.as_deref(), Some("new-session"));
        assert_eq!(actor.session_id.as_deref(), Some("new-session"));
        assert!(actor.handoff_card.is_none() && actor.pending_session.is_none());
        // A later failed turn start cannot re-abandon the already settled handoff.
        actor.start_error(anyhow!("start failed"), &mpsc::unbounded_channel().0).await;
        assert_eq!(hub.store.entry(&card.id).unwrap().data["handoff"]["status"], json!(handoff::Status::Sent));
        assert_eq!(hub.store.bot(&cfg.id).unwrap().unwrap().session_id.as_deref(), Some("new-session"));
    }

    #[test]
    fn codebuddy_refusal_error_still_means_the_prompt_was_accepted() {
        let response = Ok(json!({
            "stopReason": "refusal",
            "_meta": {"codebuddy.ai/errorMessage": r#"{"message":"sign in required"}"#}
        }));
        let done = prompt_completion(response);
        assert!(done.is_err(), "CodeBuddy's error is still surfaced to fallback handling");
        assert!(prompt_was_accepted(&done), "the valid JSON-RPC result confirms protocol acceptance");
    }

    #[test]
    fn a_forced_stop_names_what_the_turn_was_doing() {
        let tools = [
            json!({"status": "completed", "toolKind": "read"}),
            json!({"status": "in_progress", "toolKind": "execute"}),
        ];
        assert_eq!(activity(&tools, &Seg::None), (Some("execute"), None));
        assert_eq!(activity(&[json!({"status": "pending"})], &Seg::None), (Some("other"), None));
        let thought = Seg::Open {
            kind: SegKind::Thought,
            entry_id: String::new(),
            buf: String::new(),
            flushed: Instant::now(),
            dirty: false,
        };
        assert_eq!(activity(&tools[..1], &thought), (None, Some(SegKind::Thought)));
    }

    #[test]
    fn only_finished_threads_alert() {
        assert_eq!(turn_alert(false, "end_turn", false), Some(AlertKind::Done));
        assert_eq!(turn_alert(false, "end_turn", true), None, "next message queued, or a reaction held back");
        assert_eq!(turn_alert(false, "cancelled", false), None);
        assert_eq!(turn_alert(false, "max_turn_requests", false), Some(AlertKind::Failed));
        assert_eq!(turn_alert(true, "error", true), Some(AlertKind::Failed));
    }

    #[test]
    fn a_session_from_before_a_paragraph_hears_it_once() {
        let hub = crate::chat::calls::context::tests::hub();
        let bot = crate::chat::calls::context::tests::bot("b1", "Mika", "/tmp");
        let current = context::render(&hub.store, &bot);
        let precedence = Missing::Precedence.text();
        let each_turn = note(NoteKind::EachTurn, work::EACH_TURN);
        // A thread, a group's turn or a routine's run (not the bot's own chat): the user's settings, nothing else.
        assert_eq!(reminders("", &[], false, true).1, std::slice::from_ref(&precedence));
        let (owed, own) = reminders("", &[], true, true);
        assert_eq!((own.first(), own.len()), (Some(&precedence), 5), "{own:?}");
        assert!(!own.contains(&each_turn), "the whole box brief goes instead");
        // Told once: the next turns carry the box's line alone, as a current session's do.
        assert_eq!(reminders("", &owed, true, true), (Vec::new(), vec![each_turn.clone()]));
        assert_eq!(reminders("", &owed, false, true).1, [] as [String; 0]);
        // A session that holds them hears none.
        assert_eq!(reminders(&current, &[], false, true).1, [] as [String; 0]);
        assert_eq!(reminders(&current, &[], true, true).1, [each_turn]);
        assert_eq!(reminders(&current, &[], true, false).1, [] as [String; 0], "a custom command");
        // Rules for messages written before the current ones: the bot's chat server no longer repeats them.
        let stale = current.replace(&crate::chat::outbox::instructions(false), "Older message rules.");
        assert_eq!(reminders(&stale, &[], true, false).0, [Missing::Messages]);

        // What was told stays told across turns, until the instructions are rendered anew.
        let mut old = context::resolve(&hub.store, &bot, "s1").expect("a snapshot");
        old.system = old.system.replace(crate::routines::BRIEF, "");
        hub.store.kv_set("context.b1.s1", &serde_json::to_string(&old).unwrap()).unwrap();
        let (owed, _) = reminders(&old.system, &old.told, true, true);
        assert_eq!(owed, [Missing::FollowUp]);
        context::mark_told(&hub.store, "b1", &old, &[Missing::FollowUp]).unwrap();
        let next = context::resolve(&hub.store, &bot, "s1").unwrap();
        assert!(reminders(&next.system, &next.told, true, true).0.is_empty(), "told once, not each turn");
        context::invalidate(&hub.store, "b1").unwrap();
        let fresh = context::resolve(&hub.store, &bot, "s1").unwrap();
        assert!(fresh.told.is_empty() && fresh.system.contains(crate::routines::BRIEF));
    }

    fn run_finish_turn(
        bot_id: &str,
        reply_text: Option<&str>,
        bot_reply: bool,
        routine: bool,
        sent: Vec<String>,
        joined: bool,
    ) -> (Option<Entry>, Vec<Value>) {
        let hub = crate::chat::calls::context::tests::hub();
        let mut cfg = crate::chat::calls::context::tests::bot(bot_id, "TestBot", "/tmp");
        if routine {
            cfg.thread_of = Some("parent-bot".into());
        }
        hub.store.save_bot(&cfg).expect("save bot");
        let mut rx = hub.events.subscribe();
        let mut actor = super::super::fallback::tests::actor_with(cfg, hub.clone());
        let lane = Lane::main(bot_id);
        let entry_id = reply_text.map(|text| {
            hub.store.insert_entry(&lane, EntryKind::Agent, 1, &json!({"text": text})).expect("insert agent entry").id
        });
        actor.turn = Some(1);
        actor.last_text = entry_id.clone();
        if bot_reply {
            actor.reply_hops = Some(0);
        }
        if routine {
            actor.task_source = Source::Routine { id: "r1".into(), run: "run1".into() };
        }
        actor.sent = sent;
        actor.joined = joined;

        let done = Ok(json!({"stopReason": "end_turn"}));
        let _ = actor.finish_turn(&done, None);

        let entry = entry_id.and_then(|id| hub.store.entry(&id));
        let mut alerts = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "alert" {
                alerts.push(ev);
            }
        }
        (entry, alerts)
    }

    #[tokio::test]
    async fn finish_turn_silences_pass_markers_without_swallowing_real_content() {
        for (idx, text) in ["[PASS]", "(pass)", "  [pass]  ", "pass"].into_iter().enumerate() {
            let (entry, alerts) =
                run_finish_turn(&format!("b-pass-main-{idx}"), Some(text), false, false, vec![], false);
            let entry = entry.expect("trace entry exists");
            assert_ne!(entry.data["final"], json!(true), "{text:?} must stay non-final in main chat");
            assert!(alerts.is_empty(), "{text:?} must not push a Finished alert");

            let (reply_entry, reply_alerts) =
                run_finish_turn(&format!("b-pass-reply-{idx}"), Some(text), true, false, vec![], false);
            let reply_entry = reply_entry.expect("reply trace entry exists");
            assert_ne!(reply_entry.data["final"], json!(true), "{text:?} must stay non-final in BotReply turn");
            assert!(reply_alerts.is_empty(), "{text:?} must not push an alert in BotReply turn");
        }

        // Parting pass is stripped cleanly from shown replies.
        for (idx, (raw, want)) in
            [("Saved to memory. [PASS]", "Saved to memory."), ("**Done. (pass)**", "**Done.**")].into_iter().enumerate()
        {
            let (entry, alerts) = run_finish_turn(&format!("b-parting-{idx}"), Some(raw), false, false, vec![], false);
            let entry = entry.expect("entry exists");
            assert_eq!(entry.data["final"], json!(true));
            assert_eq!(entry.data["text"], json!(want));
            assert_eq!(alerts.len(), 1, "stripped answer still alerts normally");
        }

        // Real answers mentioning pass markers are never swallowed or altered.
        for (idx, real_text) in
            ["Done. Result: [PASS]", "Use (pass) when silent.", "The test got [PASS] on CI"].into_iter().enumerate()
        {
            let (entry, alerts) =
                run_finish_turn(&format!("b-keep-{idx}"), Some(real_text), false, false, vec![], false);
            let entry = entry.expect("entry exists");
            assert_eq!(entry.data["final"], json!(true), "{real_text:?} must stay visible");
            assert_eq!(entry.data["text"], json!(real_text), "{real_text:?} must stay verbatim");
            assert_eq!(alerts.len(), 1);
        }

        // Routine turn ending in [PASS] stays silent.
        let (routine_entry, _) =
            run_finish_turn("b-routine-pass", Some("All quiet. [PASS]"), false, true, vec![], false);
        assert_ne!(routine_entry.expect("routine trace").data["final"], json!(true));

        // Explicit send_message keeps its sent content even if trailing text was [PASS].
        let (joined_entry, alerts) =
            run_finish_turn("b-send-pass", Some("[PASS]"), false, false, vec!["Status delivered.".into()], true);
        assert_ne!(joined_entry.expect("joined trace").data["final"], json!(true));
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0]["alert"]["body"], json!("Status delivered."));

        // TaskReport and FollowUp host turns still silence [PASS] without alerting.
        for (idx, host_turn) in [HostTurn::TaskReport, HostTurn::FollowUp].into_iter().enumerate() {
            let hub = crate::chat::calls::context::tests::hub();
            let bot_id = format!("b-host-pass-{idx}");
            let cfg = crate::chat::calls::context::tests::bot(&bot_id, "HostPassBot", "/tmp");
            hub.store.save_bot(&cfg).expect("save bot");
            let mut rx = hub.events.subscribe();
            let mut actor = super::super::fallback::tests::actor_with(cfg, hub.clone());
            let lane = Lane::main(&bot_id);
            let entry_id =
                hub.store.insert_entry(&lane, EntryKind::Agent, 1, &json!({"text": "[PASS]"})).expect("insert").id;
            actor.turn = Some(1);
            actor.last_text = Some(entry_id.clone());
            actor.host_turn = Some(host_turn);
            let _ = actor.finish_turn(&Ok(json!({"stopReason": "end_turn"})), None);
            assert_ne!(hub.store.entry(&entry_id).expect("entry").data["final"], json!(true));
            let mut alerts = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                if ev["type"] == "alert" {
                    alerts.push(ev);
                }
            }
            assert!(alerts.is_empty(), "silent host turn must not alert");
        }
    }

    #[tokio::test]
    async fn finish_turn_preserves_exact_reply_for_bot_request_workflow_step_and_group_request() {
        for (idx, raw) in ["[PASS]", "Checks.\n[PASS]"].into_iter().enumerate() {
            // 1. Delegated BotRequest (active_request): no entry rewrite, verbatim BotReply delivered.
            let hub = crate::chat::calls::context::tests::hub();
            let sender = crate::chat::calls::context::tests::bot("sender", "Sender", "/tmp");
            let target = crate::chat::calls::context::tests::bot("target", "Target", "/tmp");
            hub.store.save_bot(&sender).expect("save sender");
            hub.store.save_bot(&target).expect("save target");
            let mut sender_rx = hub.attach_bot_for_test("sender");
            let notice = hub
                .store
                .insert_entry(&Lane::main("sender"), EntryKind::Agent, 1, &json!({"text": "req"}))
                .expect("notice");
            let mut actor = super::super::fallback::tests::actor_with(target.clone(), hub.clone());
            let entry = hub
                .store
                .insert_entry(&Lane::main(&target.id), EntryKind::Agent, 1, &json!({"text": raw}))
                .expect("insert reply entry");
            let rev_before = entry.rev;
            let req_id = format!("req-delegated-{idx}");
            let request = crate::chat::team::BotRequest::test_local_request(
                &hub,
                &req_id,
                "sender",
                &notice.id,
                "run checks",
                codync_network::Access::Allow,
            );
            work::request_wait::begin_turn(&hub, &target.id, target.owner(), &req_id, codync_network::Access::Allow);
            actor.turn = Some(1);
            actor.last_text = Some(entry.id.clone());
            actor.active_request = Some(request);
            let _ = actor.finish_turn(&Ok(json!({"stopReason": "end_turn"})), None);
            let after_entry = hub.store.entry(&entry.id).expect("entry present");
            assert_eq!(after_entry.rev, rev_before, "delegated BotRequest must not call set_entry on {raw:?}");
            assert_eq!(after_entry.data["text"], json!(raw));
            match sender_rx.try_recv().expect("sender receives BotReply") {
                super::super::Cmd::BotReply(reply) => {
                    assert_eq!(reply.request_id(), req_id);
                    assert_eq!(reply.outcome(), Ok(raw));
                }
                _other => panic!("expected Cmd::BotReply"),
            }

            // 2. Boxed BotRequest thread (task_source = Source::Request): verbatim final text.
            let thread_id = format!("req-thread-{idx}");
            let mut thread_cfg = crate::chat::calls::context::tests::bot(&thread_id, "ReqThread", "/tmp");
            thread_cfg.thread_of = Some("target".into());
            hub.store.save_bot(&thread_cfg).expect("save thread bot");
            let mut thread_actor = super::super::fallback::tests::actor_with(thread_cfg, hub.clone());
            let thread_entry = hub
                .store
                .insert_entry(&Lane::main(&thread_id), EntryKind::Agent, 1, &json!({"text": raw}))
                .expect("thread entry");
            thread_actor.turn = Some(1);
            thread_actor.last_text = Some(thread_entry.id.clone());
            thread_actor.task_source = Source::Request { id: Some(format!("req-box-{idx}")) };
            let _ = thread_actor.finish_turn(&Ok(json!({"stopReason": "end_turn"})), None);
            let saved_thread = hub.store.entry(&thread_entry.id).expect("thread entry after");
            assert_eq!(saved_thread.data["final"], json!(true));
            assert_eq!(saved_thread.data["text"], json!(raw));

            // 3. WorkflowStep: verbatim final text and non-empty workflow_steps.output.
            let wf_bot_id = format!("wf-bot-{idx}");
            let wf_bot = crate::chat::calls::context::tests::bot(&wf_bot_id, "WfBot", "/tmp");
            hub.store.save_bot(&wf_bot).expect("save wf bot");
            let _wf_rx = hub.attach_bot_for_test(&wf_bot_id);
            let graph: crate::workflows::Graph = serde_json::from_value(json!({
                "nodes": [
                    {"id": "n1", "kind": "trigger", "at": {"x": 0.0, "y": 0.0}, "fields": {"trigger": "manual"}},
                    {"id": "n2", "kind": "agent", "at": {"x": 100.0, "y": 0.0}, "fields": {"botId": wf_bot_id, "task": "Check"}}
                ],
                "edges": [{"id": "e1", "from": "n1", "to": "n2", "type": "text"}],
                "strokes": []
            }))
            .expect("valid graph");
            let created = hub
                .workflows
                .create(&hub, &format!("ExactWf-{idx}"), Some(graph), None, None, None)
                .expect("create wf");
            let wf_id = created["workflow"]["id"].as_str().expect("wf id").to_owned();
            let run =
                crate::workflows::start_run(&hub, &wf_id, &format!("req-wf-{idx}"), None, "go").expect("start run");
            let step_id = run["run"]["steps"]
                .as_array()
                .and_then(|steps| steps.iter().find(|s| s["kind"] == "agent"))
                .and_then(|s| s["id"].as_str())
                .expect("agent step id")
                .to_owned();
            let mut wf_actor = super::super::fallback::tests::actor_with(wf_bot, hub.clone());
            let wf_entry = hub
                .store
                .insert_entry(&Lane::main(&wf_bot_id), EntryKind::Agent, 1, &json!({"text": raw}))
                .expect("wf entry");
            wf_actor.turn = Some(1);
            wf_actor.last_text = Some(wf_entry.id.clone());
            wf_actor.active_workflow = Some(step_id.clone());
            let _ = wf_actor.finish_turn(&Ok(json!({"stopReason": "end_turn"})), None);
            let saved_wf = hub.store.entry(&wf_entry.id).expect("wf entry after");
            assert_eq!(saved_wf.data["final"], json!(true));
            assert_eq!(saved_wf.data["text"], json!(raw));
            let step_output: Option<String> = hub
                .store
                .with_immediate(|tx| {
                    Ok(tx.query_row("SELECT output FROM workflow_steps WHERE id = ?1", [&step_id], |r| r.get(0))?)
                })
                .expect("query step output");
            assert_eq!(step_output.as_deref(), Some(raw));

            // 4. Two-bot conversation TurnKind::Request: exact Some(raw), never None / no_text.
            let conv_bot_id = format!("conv-req-{idx}");
            let conv_bot = crate::chat::calls::context::tests::bot(&conv_bot_id, "ConvBot", "/tmp");
            hub.store.save_bot(&conv_bot).expect("save conv bot");
            let conv_lane = Lane::main(&format!("conv-{idx}"));
            let epoch = hub.groups.start_test_epoch(&conv_lane);
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut conv_actor = super::super::fallback::tests::actor_with(conv_bot, hub.clone());
            let conv_entry =
                hub.store.insert_entry(&conv_lane, EntryKind::Agent, 1, &json!({"text": raw})).expect("conv entry");
            conv_actor.lane = conv_lane.clone();
            conv_actor.turn = Some(1);
            conv_actor.last_text = Some(conv_entry.id.clone());
            conv_actor.active_group = Some(crate::chat::group::GroupTurn {
                lane: conv_lane,
                asked: crate::chat::group::Asked {
                    kind: crate::chat::group::TurnKind::Request,
                    lead: None,
                    hops: 0,
                    access: codync_network::Access::Allow,
                    fallback: None,
                    request: None,
                    delivers: None,
                },
                prompt: "request".into(),
                shown: 0,
                epoch,
                member_gen: 0,
                fresh: false,
                reply: tx,
                context: None,
                answers: Vec::new(),
                since: None,
                after_seq: None,
                remote_workspace: None,
            });
            let _ = conv_actor.finish_turn(&Ok(json!({"stopReason": "end_turn"})), None);
            let reply_out = rx.await.expect("group turn reply sent").expect("turn succeeded");
            assert_eq!(reply_out.as_deref(), Some(raw));
            let saved_conv = hub.store.entry(&conv_entry.id).expect("conv entry after");
            assert_eq!(saved_conv.data["final"], json!(true));
            assert_eq!(saved_conv.data["text"], json!(raw));
        }

        // Contrast: TurnKind::Room replying [PASS] still passes silently (Ok(None)).
        let hub = crate::chat::calls::context::tests::hub();
        let room_bot = crate::chat::calls::context::tests::bot("room-pass-bot", "RoomBot", "/tmp");
        hub.store.save_bot(&room_bot).expect("save room bot");
        let room_lane = Lane::main("room-pass");
        let epoch = hub.groups.start_test_epoch(&room_lane);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut room_actor = super::super::fallback::tests::actor_with(room_bot, hub.clone());
        let room_entry =
            hub.store.insert_entry(&room_lane, EntryKind::Agent, 1, &json!({"text": "[PASS]"})).expect("room entry");
        room_actor.lane = room_lane.clone();
        room_actor.turn = Some(1);
        room_actor.last_text = Some(room_entry.id.clone());
        room_actor.active_group = Some(crate::chat::group::GroupTurn {
            lane: room_lane,
            asked: crate::chat::group::Asked {
                kind: crate::chat::group::TurnKind::Room,
                lead: None,
                hops: 0,
                access: codync_network::Access::Allow,
                fallback: None,
                request: None,
                delivers: None,
            },
            prompt: "room".into(),
            shown: 0,
            epoch,
            member_gen: 0,
            fresh: false,
            reply: tx,
            context: None,
            answers: Vec::new(),
            since: None,
            after_seq: None,
            remote_workspace: None,
        });
        let _ = room_actor.finish_turn(&Ok(json!({"stopReason": "end_turn"})), None);
        assert_eq!(rx.await.expect("room turn reply").expect("room succeeded"), None);
        assert_ne!(hub.store.entry(&room_entry.id).expect("room entry").data["final"], json!(true));
    }

    #[test]
    fn own_and_workflow_threads_and_main_bot_foreground_bypass_shared_folder_lock() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("8"));

        let hub = crate::chat::calls::context::tests::hub();
        let owner_id = format!("own-turn-{}", uuid::Uuid::new_v4());
        let own_dir = crate::agent::workspace::path(&owner_id);
        let own_str = own_dir.to_string_lossy().into_owned();

        let owner_cfg = crate::chat::calls::context::tests::bot(&owner_id, "OwnOwner", &own_str);
        let owner_actor = super::super::fallback::tests::actor_with(owner_cfg.clone(), hub.clone());
        let (owner_prio, owner_iso) = owner_actor.turn_priority_and_isolation();
        assert_eq!(owner_prio, crate::concurrency::Priority::P0Foreground);
        assert_eq!(owner_iso, crate::concurrency::WorkIsolation::ReadOnlyOrChat);

        let thread_cfg = |suffix: &str, cwd: &str, plain: bool| BotConfig {
            id: format!("{}{suffix}", crate::store::THREAD_PREFIX),
            thread_of: Some(owner_id.clone()),
            plain,
            ..crate::chat::calls::context::tests::bot(&format!("{}{suffix}", crate::store::THREAD_PREFIX), "Th", cwd)
        };

        let mut t_bot = super::super::fallback::tests::actor_with(thread_cfg("t1", &own_str, false), hub.clone());
        t_bot.task_source = Source::Bot;
        let (p1, iso1) = t_bot.turn_priority_and_isolation();
        assert_eq!(
            (p1, iso1.clone()),
            (crate::concurrency::Priority::P1Interactive, crate::concurrency::WorkIsolation::ReadOnlyOrChat)
        );

        let mut t_user = super::super::fallback::tests::actor_with(thread_cfg("t2", &own_str, false), hub.clone());
        t_user.task_source = Source::User;
        let (p2, iso2) = t_user.turn_priority_and_isolation();
        assert_eq!(
            (p2, iso2.clone()),
            (crate::concurrency::Priority::P0Foreground, crate::concurrency::WorkIsolation::ReadOnlyOrChat)
        );

        let plain_task_id = uuid::Uuid::new_v4().to_string();
        let plain_dir = crate::service::data_dir().join("threads").join(&plain_task_id);
        let plain_str = plain_dir.to_string_lossy().into_owned();
        let mut t_plain = super::super::fallback::tests::actor_with(thread_cfg("tp", &plain_str, true), hub.clone());
        t_plain.task_source = Source::User;
        let (pp, isop) = t_plain.turn_priority_and_isolation();
        assert_eq!(
            (pp, isop.clone()),
            (crate::concurrency::Priority::P0Foreground, crate::concurrency::WorkIsolation::ReadOnlyOrChat)
        );

        let wf_dir = crate::agent::workspace::workflow_path(&format!("wf-turn-{}", uuid::Uuid::new_v4()));
        let wf_str = wf_dir.to_string_lossy().into_owned();
        let mut t_wf = super::super::fallback::tests::actor_with(
            crate::chat::calls::context::tests::bot(&owner_id, "WfOwner", &wf_str),
            hub.clone(),
        );
        t_wf.active_workflow = Some("step-1".into());
        let (pwf, isowf) = t_wf.turn_priority_and_isolation();
        assert_eq!(
            (pwf, isowf.clone()),
            (crate::concurrency::Priority::P3Routine, crate::concurrency::WorkIsolation::ReadOnlyOrChat)
        );

        let mut group_cfg = crate::chat::calls::context::tests::bot(
            &format!("{}g1", crate::store::GROUP_CHAT_PREFIX),
            "GroupRoom",
            &own_str,
        );
        group_cfg.thread_of = None;
        let group_actor = super::super::fallback::tests::actor_with(group_cfg, hub.clone());
        assert_eq!(group_actor.turn_priority_and_isolation().1, crate::concurrency::WorkIsolation::ReadOnlyOrChat);

        // All own_folder, plain, workflow, and foreground turns acquire permits simultaneously without blocking.
        let _g0 = hub.concurrency.try_acquire(owner_prio, &owner_iso).expect("owner fg permit");
        let _g1 = hub.concurrency.try_acquire(p1, &iso1).expect("own_folder bot thread permit");
        let _g2 = hub.concurrency.try_acquire(p2, &iso2).expect("own_folder user thread permit");
        let _gp = hub.concurrency.try_acquire(pp, &isop).expect("plain own_folder permit");
        let _gw = hub.concurrency.try_acquire(pwf, &isowf).expect("workflow folder permit");

        let _ = std::fs::remove_dir_all(&plain_dir);
    }

    #[test]
    fn external_folder_serializes_background_threads_but_never_blocks_main_bot_chat_or_ask_chat() {
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, Some("8"));

        let hub = crate::chat::calls::context::tests::hub();
        let ext_dir = std::env::temp_dir().join(format!("codync-turn-ext-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
        let ext_str = ext_dir.to_string_lossy().into_owned();

        let owner_cfg = crate::chat::calls::context::tests::bot("ext-owner", "ExtOwner", &ext_str);
        let make_thread = |id_suffix: &str| BotConfig {
            id: format!("{}{id_suffix}", crate::store::THREAD_PREFIX),
            thread_of: Some(owner_cfg.id.clone()),
            ..crate::chat::calls::context::tests::bot(
                &format!("{}{id_suffix}", crate::store::THREAD_PREFIX),
                "ExtThread",
                &ext_str,
            )
        };

        let mut th1 = super::super::fallback::tests::actor_with(make_thread("e1"), hub.clone());
        th1.task_source = Source::Bot;
        let (p1, iso1) = th1.turn_priority_and_isolation();
        assert_eq!(p1, crate::concurrency::Priority::P1Interactive);
        assert_eq!(iso1, crate::concurrency::WorkIsolation::SharedFolder(ext_dir.clone()));

        let mut th2 = super::super::fallback::tests::actor_with(make_thread("e2"), hub.clone());
        th2.task_source = Source::Routine { id: "r1".into(), run: "run1".into() };
        let (p2, iso2) = th2.turn_priority_and_isolation();
        assert_eq!(p2, crate::concurrency::Priority::P3Routine);
        assert_eq!(iso2, crate::concurrency::WorkIsolation::SharedFolder(ext_dir.clone()));

        // While thread 1 holds the external SharedFolder lease, thread 2 and workflow on external dir wait.
        let held = hub.concurrency.try_acquire(p1, &iso1).expect("ext thread 1 acquires");
        assert!(hub.concurrency.try_acquire(p2, &iso2).is_none(), "second external thread must serialize");

        let mut wf_ext = super::super::fallback::tests::actor_with(owner_cfg.clone(), hub.clone());
        wf_ext.active_workflow = Some("wf-ext-step".into());
        let (pwf, isowf) = wf_ext.turn_priority_and_isolation();
        assert_eq!(
            (pwf, isowf.clone()),
            (crate::concurrency::Priority::P3Routine, crate::concurrency::WorkIsolation::SharedFolder(ext_dir.clone()))
        );
        assert!(hub.concurrency.try_acquire(pwf, &isowf).is_none(), "workflow on external dir must still serialize");

        // Main bot foreground user message AND ask_chat/TaskAnswer NEVER block on that SharedFolder lease.
        let main_fg = super::super::fallback::tests::actor_with(owner_cfg.clone(), hub.clone());
        let (p_fg, iso_fg) = main_fg.turn_priority_and_isolation();
        assert_eq!(
            (p_fg, iso_fg.clone()),
            (crate::concurrency::Priority::P0Foreground, crate::concurrency::WorkIsolation::ReadOnlyOrChat)
        );
        let fg_permit = hub.concurrency.try_acquire(p_fg, &iso_fg);
        assert!(fg_permit.is_some(), "main bot foreground turn must not block on external SharedFolder lease");

        let mut main_ask = super::super::fallback::tests::actor_with(owner_cfg, hub.clone());
        main_ask.host_turn = Some(HostTurn::TaskAnswer);
        let (p_ask, iso_ask) = main_ask.turn_priority_and_isolation();
        assert_eq!(
            (p_ask, iso_ask.clone()),
            (crate::concurrency::Priority::P1Interactive, crate::concurrency::WorkIsolation::ReadOnlyOrChat)
        );
        assert!(
            hub.concurrency.try_acquire(p_ask, &iso_ask).is_some(),
            "ask_chat TaskAnswer must not deadlock behind thread SharedFolder lease"
        );

        drop(fg_permit);
        drop(held);
        let _ = std::fs::remove_dir_all(&ext_dir);
    }

    #[tokio::test]
    async fn start_turn_reports_queued_while_blocked_and_never_flashes_queued_when_permit_is_free() {
        let hub = crate::chat::calls::context::tests::hub();
        let ext_dir = std::env::temp_dir().join(format!("codync-start-queued-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
        let ext_str = ext_dir.to_string_lossy().into_owned();

        let owner_id = format!("start-owner-{}", uuid::Uuid::new_v4());
        let owner_cfg = crate::chat::calls::context::tests::bot(&owner_id, "StartOwner", &ext_str);
        hub.store.save_bot(&owner_cfg).expect("save owner");

        // Part 1: External folder thread waits behind an active SharedFolder lease -> shows "Queued", then "Starting…".
        let th_id = format!("{}queued", crate::store::THREAD_PREFIX);
        let th_cfg = BotConfig {
            id: th_id.clone(),
            thread_of: Some(owner_id.clone()),
            backend: "nonexistent-test-backend".into(),
            ..crate::chat::calls::context::tests::bot(&th_id, "QueuedThread", &ext_str)
        };
        hub.store.save_bot(&th_cfg).expect("save thread");
        let lane = Lane::main(&th_id);
        let entry = hub.store.insert_entry(&lane, EntryKind::User, 1, &json!({"text": "hi"})).expect("insert entry");

        let blocker = hub
            .concurrency
            .try_acquire(
                crate::concurrency::Priority::P3Routine,
                &crate::concurrency::WorkIsolation::SharedFolder(ext_dir.clone()),
            )
            .expect("hold external folder lock");

        let mut actor = super::super::fallback::tests::actor_with(th_cfg, hub.clone());
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        let entry_id = entry.id.clone();
        let first_done_tx = done_tx.clone();
        let handle = tokio::spawn(async move {
            let _ = actor.start_turn(lane, &[entry_id], "hi", false, &first_done_tx).await;
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let rt = hub.runtime(&th_id);
            if rt.status == BotStatus::Working && rt.activity == "Queued" {
                break;
            }
            assert_ne!(rt.activity, "Starting…", "blocked turn must not show Starting… before acquiring permit");
            assert!(Instant::now() < deadline, "timed out waiting for Queued runtime activity: {rt:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(hub.runtime(&th_id).activity, "Queued", "activity must stay Queued until permit is released");

        drop(blocker);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("start_turn finishes after permit")
            .expect("join ok");
        assert_eq!(hub.runtime(&th_id).activity, "Starting…", "activity switches to Starting… once permit is granted");

        // Part 2: Uncontended own_folder thread starts directly in "Starting…" without flashing "Queued".
        let own_owner_id = format!("own-direct-{}", uuid::Uuid::new_v4());
        let own_dir = crate::agent::workspace::path(&own_owner_id);
        std::fs::create_dir_all(&own_dir).expect("mkdir own");
        let own_str = own_dir.to_string_lossy().into_owned();
        let own_owner_cfg = crate::chat::calls::context::tests::bot(&own_owner_id, "OwnDirect", &own_str);
        hub.store.save_bot(&own_owner_cfg).expect("save own owner");

        let own_th_id = format!("{}direct", crate::store::THREAD_PREFIX);
        let own_th_cfg = BotConfig {
            id: own_th_id.clone(),
            thread_of: Some(own_owner_id.clone()),
            backend: "nonexistent-test-backend".into(),
            ..crate::chat::calls::context::tests::bot(&own_th_id, "DirectThread", &own_str)
        };
        hub.store.save_bot(&own_th_cfg).expect("save own thread");
        let own_lane = Lane::main(&own_th_id);
        let own_entry =
            hub.store.insert_entry(&own_lane, EntryKind::User, 1, &json!({"text": "go"})).expect("insert own entry");

        let _fg_held = hub
            .concurrency
            .try_acquire(crate::concurrency::Priority::P0Foreground, &crate::concurrency::WorkIsolation::ReadOnlyOrChat)
            .expect("hold foreground permit");
        let mut rx = hub.events.subscribe();
        let mut own_actor = super::super::fallback::tests::actor_with(own_th_cfg, hub.clone());
        let _ = own_actor.start_turn(own_lane, &[own_entry.id], "go", false, &done_tx).await;

        assert_eq!(hub.runtime(&own_th_id).activity, "Starting…");
        let mut saw_bot_event = false;
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "bot" {
                saw_bot_event = true;
                let serialized = serde_json::to_string(&ev["bot"]).expect("serialize bot event");
                assert!(!serialized.contains("\"Queued\""), "uncontended thread must never flash Queued: {serialized}");
            }
        }
        assert!(saw_bot_event, "expected bot runtime event during start_turn");

        let _ = std::fs::remove_dir_all(&ext_dir);
        let _ = std::fs::remove_dir_all(own_dir.parent().unwrap_or(&own_dir));
    }
}
