//! Commands from clients and the queue of turns waiting for the bot.

use super::decisions::Picked;
use super::{Actor, CANCEL_GRACE, Cmd, Done, HostTurn, Inflight, NoticeStyle, Queued, RESUME_PROMPT, Seg, StartedBy};
use crate::agent::fallback::carry::Change;
use crate::agent::own_memory;
use crate::chat::group::TurnKind;
use crate::chat::memory;
use crate::chat::work::{self, Failure, Outcome};
use crate::hub::BotStatus;
use crate::prompt::{self, NoteKind};
use crate::store::{Lane, now_ms};
use anyhow::{Result, anyhow};
use codync_agent::acp::StoppedPrompt;
use codync_network::Access;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Upper bound on external mode-switch / agent-restart work inside `Cmd::Reconfigure` so a hung subprocess never
/// freezes the bot actor's command loop or heartbeat tick.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(15);

fn switch_timeout() -> Duration {
    std::env::var("CODYNC_SWITCH_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .map_or(SWITCH_TIMEOUT, Duration::from_secs)
}

impl Actor {
    #[cfg_attr(not(test), allow(clippy::unused_self, reason = "the test build overrides the timeout"))]
    fn reconfigure_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(d) = self.switch_timeout_override {
            return d;
        }
        switch_timeout()
    }
}

impl Actor {
    pub(super) async fn on_cmd(&mut self, cmd: Cmd, done_tx: &mpsc::UnboundedSender<Done>) -> bool {
        match cmd {
            Cmd::RefreshTools => self.restart_stale(),
            Cmd::KeeperRestarted => self.keeper_restarted().await,
            Cmd::FollowUp(id) => self.enqueue(Queued::FollowUp(id), done_tx).await,
            Cmd::TaskReport(report) => self.enqueue(Queued::TaskReport(report), done_tx).await,
            Cmd::WorkflowStep { step_id } => self.enqueue(Queued::WorkflowStep(step_id), done_tx).await,
            Cmd::WorkflowStop { step_id } => self.stop_workflow(&step_id).await,
            Cmd::WorkflowHandoff { prompt } => self.enqueue(Queued::WorkflowHandoff(prompt), done_tx).await,
            Cmd::Watchdog(stuck) => {
                // A newer look at the thread stands for one still waiting.
                self.queue.retain(|q| !matches!(q, Queued::Watchdog(s) if s.thread() == stuck.thread()));
                self.enqueue(Queued::Watchdog(stuck), done_tx).await;
            }
            Cmd::TaskAnswer { prompt, hops, access, question } => {
                self.enqueue(Queued::TaskAnswer { prompt, hops, access, question }, done_tx).await;
            }
            Cmd::Send { lane, entry_id, mut text } => {
                // What the user writes where a card waits answers it (a thread's too): the agent reads it.
                if !self.try_decision_message(&lane, &entry_id, &mut text) {
                    self.enqueue(Queued::User { lane, entry_id, text }, done_tx).await;
                }
            }
            Cmd::Steer { entry_id } => self.steer(entry_id).await,
            Cmd::PeerGone { thread, data } => work::peer::told_gone(&self.hub, &self.cfg, &thread, data),
            Cmd::Steered { entry_id, outcome } => self.steer_answered(&entry_id, &outcome, done_tx).await,
            Cmd::Unqueue { entry_id } => self.unqueue(&entry_id),
            Cmd::Recall { entry_id, ask, reply } => {
                let _ = reply.send(self.recall(&entry_id, ask));
            }
            Cmd::Group(turn) => {
                // The room asks again: this turn answers for any still waiting there, but not a request, a reply or a
                // thread's question, which only a turn of its own delivers.
                self.queue.retain(
                    |q| !matches!(q, Queued::Group(g) if g.lane == turn.lane && !g.asked.kind.keeps_its_place()),
                );
                self.enqueue(Queued::Group(turn), done_tx).await;
            }
            // A group chat works for its room alone: the room's Stop is its Stop, which ends whatever it does
            // (the work a card it raised goes on with too) and marks what waited as cancelled.
            Cmd::CancelGroup { .. } if self.cfg.is_group_chat() => self.stop().await,
            Cmd::CancelGroup { chat } => {
                // Dropping a queued turn's reply tells the room it won't come.
                self.queue.retain(|q| !matches!(q, Queued::Group(g) if g.lane.chat == chat));
                if self.active_group.as_ref().is_some_and(|g| g.lane.chat == chat) {
                    self.cancel_turn().await;
                }
            }
            // Remote group turns run directly on the member's group chat actor (`groupchat-<group>.<member>`),
            // outside the bot's box, reusing the group chat's session and remote workspace binding.
            Cmd::BotRequest(request) if self.cfg.is_group_chat() => {
                self.enqueue(Queued::BotRequest(request), done_tx).await;
            }
            // A thread or a group has no box: dropped, the request is cancelled before it ran.
            Cmd::BotRequest(request) if self.cfg.is_thread() || self.cfg.is_group() => {
                tracing::warn!(bot = %self.cfg.id, "a bot request reached a thread or a group");
                drop(request);
            }
            // A task in its box, so the chat stays free.
            Cmd::BotRequest(request) => work::add_request(&self.hub, &self.cfg.id, request),
            Cmd::CancelRequest { request_id } => self.cancel_request(&request_id).await,
            Cmd::BotReply(reply) => self.enqueue(Queued::BotReply(reply), done_tx).await,
            Cmd::Prompt { text, call } => self.enqueue(Queued::Prompt { text, call }, done_tx).await,
            Cmd::SendToUser { text, quote, reply } => {
                let _ = reply.send(self.send_to_user(text, quote));
            }
            Cmd::Ask { data, started_at, reply } => {
                // A call that gave up waiting was told the card isn't up: it doesn't go up, or comes down again.
                if !reply.is_closed() && reply.send(self.ask(data, started_at)).is_err_and(|posted| posted.is_ok()) {
                    self.expire_open_card(crate::chat::decision::Expiry::Cancelled);
                }
            }
            Cmd::Decision { entry_id, choice, by, reply } => {
                if !reply.is_closed() {
                    // `request_decision`'s card is open: a press on it is the asker's next message.
                    self.expire_abandoned_decisions();
                    let answer = if self.open_card.as_ref().is_some_and(|card| card.id == entry_id) {
                        self.answer_open_card(&entry_id, &choice, by.as_ref().map_or(Picked::User, Picked::App))
                    } else {
                        self.decided(&entry_id, &choice, None, by.as_ref())
                    };
                    let _ = reply.send(answer);
                }
            }
            Cmd::AnswerForUser { answer, message, reply } => {
                if !reply.is_closed() {
                    let _ = reply.send(self.answer_for_user(&answer, &message));
                }
            }
            Cmd::React { emoji, to, reply } => {
                let _ = reply.send(self.react(&emoji, to.as_deref()));
            }
            Cmd::SendFile { path, name, text, quote, cancelled, reply } => {
                self.begin_file(path, name, text, quote, cancelled, reply);
            }
            Cmd::PostArtifact { data, reply } => {
                let _ = reply.send(self.post_artifact(data));
            }
            Cmd::Stop => self.stop().await,
            Cmd::StopHung { step } => {
                if self.turn.is_some() && self.queue.is_empty() && work::hung_at(&self.hub, &self.cfg.id, step) {
                    self.hub.end_turn(&self.cfg.id);
                    self.cancel_turn().await;
                }
            }
            // A thread whose card is in the thread itself (a plan's) keeps it open: the user is there to answer it.
            Cmd::TaskOver if self.cfg.cards_in_chat() => {
                self.expire_open_card(crate::chat::decision::Expiry::TaskEnded);
            }
            Cmd::TaskOver => {}
            Cmd::Permission { entry_id, option_id } => self.answer_permission(&entry_id, option_id).await,
            Cmd::Approve { title, detail, reply, allow_idle } => self.ask_approval(&title, &detail, reply, allow_idle),
            Cmd::NewSession(by) => {
                // Only the running turn stops: queued messages and follow-ups run in the new session; queued
                // workflow steps still run, each in its own.
                self.cancel_turn().await;
                self.forget_session();
                let drawn = by == StartedBy::User;
                // Before the new start is marked, so no agent is ever told what came before the divider.
                if drawn {
                    self.new_session_line();
                }
                self.forget_parked();
                // The queued messages run in the new session, so the chat shows them below its divider.
                if drawn {
                    self.requeue_below();
                }
                self.drop_handoff();
                // Retain and summarize completed exchanges even when the user starts afresh.
                let _ = self.dreamer.send(memory::DreamEvent::Flush);
            }
            Cmd::Rewind { entry_id, folder, reply } => self.rewind(&entry_id, folder, reply).await,
            Cmd::RecallStopped { ask, reply } => {
                let _ = reply.send(self.recall_stopped(ask).await);
            }
            Cmd::SwitchBack => self.switch_back().await,
            Cmd::Dream(turn) => {
                let _ = self.dreamer.send(memory::DreamEvent::Turn(turn));
            }
            Cmd::DreamRecount => {
                let _ = self.dreamer.send(memory::DreamEvent::Recount);
            }
            Cmd::CallEnded { call } => {
                if self.turn_call.as_ref() == Some(&call) {
                    self.turn_call = None;
                }
                let _ = self.dreamer.send(memory::DreamEvent::Flush);
            }
            Cmd::Reconfigure(mut base) => {
                if self.cfg.is_group_chat() && base.remote_group_workspace.is_none() {
                    base.remote_group_workspace = self.hub.remote_workspace_for(&self.cfg.id);
                }
                // A task thread's folder is its own (`enter_worktree`): its bot's changes (`work::bot_changed`)
                // keep it. A group chat answers in its bot's.
                if self.cfg.in_box() {
                    base.cwd.clone_from(&self.base.cwd);
                }
                let old = std::mem::replace(&mut self.base, *base);
                self.versions.ready(&self.hub, &self.base);
                let on_step0 = crate::agent::fallback::step_of_in(
                    &self.hub.store,
                    &old,
                    &crate::agent::fallback::key_of(&self.cfg),
                ) == Some(0);
                let primary_changed = old.backend != self.base.backend
                    || old.command != self.base.command
                    || old.login_profile != self.base.login_profile
                    || old.model != self.base.model
                    || old.model_options != self.base.model_options;
                // On its own agent, take the new Step 0; while on a fallback, keep running it here so
                // `switched_by_user` doesn't mistake returning to Step 0 for a manual switch, then switch back
                // cleanly below if the primary agent/login/model changed.
                let mut cfg = if on_step0 {
                    crate::agent::fallback::effective_in(&self.hub.store, &self.base, 0)
                } else {
                    super::fallback::running_in(&self.hub.store, &self.base, &self.cfg)
                };
                super::fallback::keep_settled_model_in(&self.hub.store, &old, &self.base, &self.cfg, &mut cfg);
                // The harness reads its own memory's switch when it starts: an agent that can resume its session
                // restarts into it, one that can't starts afresh.
                let memory_changed = own_memory::kept(&cfg) != own_memory::kept(&self.cfg);
                let resumes = self.conn.as_ref().is_none_or(|c| c.sessions.reopen().is_some());
                // Each starts a new session, so each owes a recap below.
                let new_folder = cfg.cwd != self.cfg.cwd;
                let new_model = cfg.model != self.cfg.model || cfg.model_options != self.cfg.model_options;
                let new_login = cfg.backend != self.cfg.backend
                    || cfg.command != self.cfg.command
                    || cfg.login_profile != self.cfg.login_profile;
                // Another login of the same agent, whose logins share their sessions: it starts again on that login in
                // the session it was in (`switched_by_user` owes the recap for when that fails).
                let reopens = new_login
                    && cfg.command == self.cfg.command
                    && resumes
                    && !new_folder
                    && !new_model
                    && super::fallback::carries_session(&self.cfg.backend, &cfg);
                let restart = (new_login && !reopens) || new_folder || new_model || (memory_changed && !resumes);
                self.restart_before_turn |= reopens
                    || cfg.connectors != self.cfg.connectors
                    || cfg.computer != self.cfg.computer
                    || cfg.manage_team != self.cfg.manage_team
                    || cfg.remote_group_workspace != self.cfg.remote_group_workspace
                    // The project's agent config is read when the agent starts (`agent::project_settings`).
                    || crate::agent::project_settings::linked(&cfg) != crate::agent::project_settings::linked(&self.cfg)
                    || memory_changed
                    // Codync's memory tools come or go with Codync's memory (`chat::memory::on`, of the bot as saved).
                    || memory::on(&self.base) != memory::on(&old)
                    // The size the agent compacts at is read when it starts too (`compaction::agent_compact_at`; one
                    // under Claude Code's minimum, which it ignores, restarts it all the same).
                    || super::compaction::agent_compact_at(&cfg) != super::compaction::agent_compact_at(&self.cfg);
                // Live sessions switch before their next turn (see `fast_mode`); the running turn's mode right away.
                let fast_changed = cfg.fast_mode != self.cfg.fast_mode;
                let mode_changed = cfg.mode != self.cfg.mode;
                let turbo_changed = super::modes::crosses_turbo(&self.cfg, &cfg);
                self.restart_before_turn |= turbo_changed;
                let threshold_changed = cfg.compaction != self.cfg.compaction;
                // Name, description and skill changes reach the agent as a profile update
                // on the next message (see `context`).
                self.switched_by_user(&cfg);
                if new_folder && !self.cfg.is_thread() {
                    self.changed_in_place(Change::Folder);
                }
                // A switch of login owes its recap above (`switched_by_user`); one of model on it, here.
                if new_model {
                    self.changed_in_place(Change::Model);
                }
                self.cfg = cfg;
                if new_login || new_model {
                    // Read again for the new one on its next turn (`note_agents_own_size`), from its own agent.
                    self.set_agents_own_size(None);
                }
                if threshold_changed {
                    self.threshold_changed();
                }
                if fast_changed {
                    self.fast_mode_changed();
                }
                let timeout = self.reconfigure_timeout();
                // A running turn keeps its process: the next turn retires it (`start_turn`), as a restart waits.
                if self.turn.is_none() && (turbo_changed || self.conn.as_ref().is_some_and(|c| c.turbo)) {
                    let _ = tokio::time::timeout(timeout, self.enforce_turn_turbo_boundary()).await;
                }
                let mode_changed = mode_changed && !turbo_changed;
                if mode_changed && tokio::time::timeout(timeout, self.mode_changed()).await.is_err() {
                    tracing::warn!(
                        bot = %self.cfg.id,
                        timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                        "mode_changed timed out during Reconfigure; killing stalled agent"
                    );
                    let _ = tokio::time::timeout(timeout, self.kill_agent()).await;
                    self.restart_before_turn = true;
                }
                if memory_changed {
                    // Claude Code's notes come or go on the memory screen.
                    memory::screen_changed(&self.hub, &self.cfg.id);
                }
                // The running turn finishes first: it may be the bot changing its own model (`update_bot`).
                if restart && self.turn.is_some() {
                    self.restart_after_turn = true;
                } else if restart && tokio::time::timeout(timeout, self.restart_agent()).await.is_err() {
                    tracing::warn!(
                        bot = %self.cfg.id,
                        timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                        "restart_agent timed out during Reconfigure; forcing session reset"
                    );
                    for slot in self.run_slots() {
                        self.set_session(Some(&slot), None);
                    }
                    self.forget_session();
                    self.restart_before_turn = true;
                }
                self.settle_chain(&old).await;
                if !on_step0 && primary_changed {
                    self.return_after_primary_change().await;
                }
            }
            Cmd::Shutdown => return false,
        }
        true
    }

    /// A turbo process is a permission boundary: a turn may only reuse it while the bot's mode and this turn's
    /// ceiling still allow it, and it may only start a new one when the official CLI can carry the flag. A restricted
    /// process left by a ceiling turn is retired the same way once a turn may use Turbo again.
    pub(super) async fn enforce_turn_turbo_boundary(&mut self) {
        let current = self.conn.as_ref().is_some_and(|c| c.turbo);
        let wanted = super::modes::turbo_process_wanted(&self.cfg, &self.hub, current);
        let acp = self.conn.as_ref().filter(|c| c.turbo != wanted).map(|c| c.acp.clone());
        if let Some(acp) = acp {
            tracing::info!(bot = %self.cfg.id, current, wanted, "retiring an agent process across a Turbo boundary");
            let sid = self.turn_session.clone().or_else(|| self.session_id.clone());
            if let Some(sid) = sid.as_deref() {
                self.close_reopenable(sid).await;
            }
            self.restart_before_turn = true;
            acp.kill().await;
            self.background_lost();
            self.conn = None;
        }
    }

    /// Queues `item`, and starts it right away when the bot is free.
    async fn enqueue(&mut self, item: Queued, done_tx: &mpsc::UnboundedSender<Done>) {
        self.queue.push_back(item);
        if self.turn.is_none() {
            self.next_in_queue(done_tx).await;
        }
    }

    pub(super) async fn stop(&mut self) {
        self.hub.end_turn(&self.cfg.id);
        // A thread whose task waits between turns for an answer (its card's, its chat's) has no turn to cancel.
        let waited = self.turn.is_none()
            && self.cfg.is_thread()
            && (self.open_card.is_some() || work::ask_chat::waits(&self.hub, &self.cfg.id));
        // Stop means "stop everything": the question the bot left open goes too.
        self.expire_open_card(crate::chat::decision::Expiry::Stopped);
        if let Err(error) = self.hub.routines.drop_queued_follow_ups(&self.hub, &self.cfg.id) {
            tracing::error!(error = format!("{error:#}"), "couldn't drop queued follow-ups");
        }
        // Queued messages are dropped too: Stop means "stop everything".
        for queued in std::mem::take(&mut self.queue) {
            match queued {
                Queued::WorkflowStep(step) => {
                    self.hub.workflows.finish(&self.hub, &step, None, None, true);
                }
                // A task's report, and a thread's answer to the bot's question, are news the user still wants.
                Queued::TaskReport(_) | Queued::TaskAnswer { .. } | Queued::WorkflowHandoff(_) => {
                    self.queue.push_back(queued);
                }
                // Its notice keeps the outcome; a host restart doesn't bring back what the user stopped.
                Queued::BotReply(reply) => crate::chat::team::relayed(&self.hub, std::slice::from_ref(&reply), &[]),
                Queued::BotRequest(request) => request.cancel(),
                Queued::User { entry_id, .. } => {
                    if let Some(mut e) = self.hub.store.entry(&entry_id) {
                        e.data["status"] = "cancelled".into();
                        self.hub.set_entry(&entry_id, &e.data);
                        work::reply::withdrawn(&self.hub, &self.cfg, &e.data);
                    }
                }
                _ => {}
            }
        }
        self.cancel_turn().await;
        if self.cfg.is_group_chat() || self.active_request.is_some() {
            work::request_wait::cancel_direct_actor(&self.hub, &self.cfg.id);
        }
        // A thread whose task waited for a sign-in has no turn to cancel: it no longer needs the user, and its box is
        // looked over again (its task stopped or gave way, so the thread ends).
        if waited
            || (self.turn.is_none()
                && self.cfg.is_thread()
                && self.hub.runtime(&self.id()).status == BotStatus::NeedsYou)
        {
            self.hub.set_runtime(&self.id(), |r| {
                r.status = BotStatus::Idle;
                r.activity.clear();
            });
            self.turn_over(Outcome::Stopped);
        }
        // Nor does one whose task waits on what its agent runs in the background: that stops with its agent.
        if self.turn.is_none() && self.cfg.is_thread() && self.runs_in_background() {
            self.hub.set_runtime(&self.id(), |r| r.background.clear());
            self.kill_agent().await;
            self.turn_over(Outcome::Stopped);
        }
    }

    async fn cancel_request(&mut self, request_id: &str) {
        if work::request_wait::cancel_request(&self.hub, request_id) {
            return;
        }
        if self.cfg.is_group_chat() || self.active_request.is_some() {
            if self.active_request.as_ref().is_some_and(|r| r.request_id() == request_id) {
                self.cancel_turn().await;
                return;
            }
            if let Some(pos) =
                self.queue.iter().position(|q| matches!(q, Queued::BotRequest(r) if r.request_id() == request_id))
                && let Some(Queued::BotRequest(request)) = self.queue.remove(pos)
            {
                request.cancel();
                return;
            }
            if self.cfg.is_group_chat() {
                return;
            }
        }
        if let Err(error) = work::stop_request(&self.hub, &self.cfg.id, request_id) {
            tracing::warn!(
                bot = %self.cfg.id,
                request = request_id,
                error = format!("{error:#}"),
                "couldn't stop boxed bot request"
            );
        }
    }

    async fn stop_workflow(&mut self, step_id: &str) {
        self.queue.retain(|queued| !matches!(queued, Queued::WorkflowStep(id) if id == step_id));
        if self.active_workflow.as_deref() == Some(step_id) {
            self.cancel_turn().await;
        } else {
            self.hub.workflows.finish(&self.hub, step_id, None, None, true);
        }
    }

    /// Stops the running turn only (queued ones stay).
    pub(super) async fn cancel_turn(&mut self) {
        if self.turn.is_none() {
            return;
        }
        self.stop_requested = true;
        self.expire_decisions(crate::chat::decision::Expiry::Stopped);
        self.cancel_deadline.get_or_insert_with(|| Instant::now() + CANCEL_GRACE);
        self.files.cancel();
        let ids: Vec<String> = self.perms.keys().cloned().collect();
        for id in ids {
            self.answer_permission(&id, None).await;
        }
        if let (Some(c), Some(sid)) = (&self.conn, &self.turn_session) {
            let _ = c.acp.session(sid).cancel().await;
            let unspoken = self.agent_text.is_empty() && self.tools.is_empty() && matches!(self.seg, Seg::None);
            if unspoken
                && c.sessions.answers_early_stops_late()
                && let (Some(id), Some(sent)) = (self.prompt_id, self.prompt_sent)
            {
                let (session, cwd) = (sid.clone(), self.cfg.cwd.clone());
                c.acp.end_late_stop(StoppedPrompt { id, session, cwd, sent });
            }
        }
    }

    /// A new agent, model, command, folder or memory: the agent starts again with a fresh context.
    pub(super) async fn restart_agent(&mut self) {
        self.files.cancel();
        self.kill_agent().await;
        for slot in self.run_slots() {
            self.set_session(Some(&slot), None);
        }
        self.forget_session();
    }

    fn take_handoff_result(&mut self) -> Result<()> {
        self.handoff = match self.take_handoff()? {
            Some(handoff) => Some(handoff),
            None => self.handoff.take(),
        };
        Ok(())
    }

    pub(super) async fn next_in_queue(&mut self, done_tx: &mpsc::UnboundedSender<Done>) {
        if self.defer_queue_start {
            return;
        }
        // A rewind stopped the turn that just ended: it goes first, and takes what waited after its message.
        self.finish_rewind().await;
        if self.turn.is_none() && std::mem::take(&mut self.restart_after_turn) {
            self.restart_agent().await;
        }
        let main = Lane::main(&self.cfg.id);
        while self.turn.is_none() && !self.queue.is_empty() && !self.shutting_down && self.pending_cmds.is_empty() {
            // What the rest of the queue works on is the user's, or this computer's own: only bot replies, held
            // reports/answers or restricted messages carry a ceiling. Don't retire a process here before the item's
            // own access is known (a restricted Group, BotReply, TaskReport, TaskAnswer or thread sets it below).
            self.turn_carried = None;
            self.hub.ceilings.hold(&self.cfg.id, crate::chat::team::Hold::FREE);
            // User messages strictly take priority over background bot replies, task reports, follow-ups, etc.
            // (a due compaction still keeps its place at the front), without batching across lanes or hold levels.
            if let Some((lane, batch)) =
                pop_priority_user_batch_with(&mut self.queue, |id| entry_hold_in(&self.hub.store, &self.cfg, id))
            {
                let ids: Vec<String> = batch.iter().map(|(id, _)| id.clone()).collect();
                let text = batch.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n\n");
                // A handoff waiting in the chat starts a new conversation with this message, as does one already taken
                // for a turn that couldn't start.
                if lane == main
                    && let Err(error) = self.take_handoff_result()
                {
                    // Do not prompt the user without the Ready handoff when its durable InFlight transition failed:
                    // that would leave the same card replayable by a later message.
                    tracing::error!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't take the pending handoff");
                    // `pop_priority_user_batch_with` already removed these messages. Restore them ahead of the rest
                    // so this failure drops nothing and the user's next wake-up still finds them.
                    self.queue.extend(batch.into_iter().map(|(entry_id, text)| Queued::User {
                        lane: lane.clone(),
                        entry_id,
                        text,
                    }));
                    self.start_failed(&error);
                    break;
                }
                if let Err(e) = self.start_turn(lane, &ids, &text, false, done_tx).await
                    && self.start_error(e, done_tx).await
                {
                    break;
                }
                continue;
            }
            match self.queue.front() {
                Some(Queued::WorkflowStep(_)) => {
                    let Some(Queued::WorkflowStep(id)) = self.queue.pop_front() else {
                        unreachable!("front is a workflow step")
                    };
                    self.active_workflow = Some(id.clone());
                    match crate::workflows::agent_begin(&self.hub, &id) {
                        Ok(Some(prepared)) => {
                            self.routine_deadline = Some(Instant::now() + prepared.timeout);
                            let result = self.start_turn(prepared.lane, &[], &prepared.prompt, false, done_tx).await;
                            if let Err(error) = result {
                                if let Some(cancelled) = error.downcast_ref::<super::PermitWaitCancelled>() {
                                    if self.handle_permit_cancel(*cancelled).await {
                                        break;
                                    }
                                } else {
                                    self.fail_unstarted_workflow(&id, &error);
                                }
                            } else if let Err(error) = crate::workflows::agent_mark_started(&self.hub, &id) {
                                tracing::warn!(error = format!("{error:#}"), "couldn't mark a workflow step started");
                            }
                        }
                        Ok(None) => self.active_workflow = None,
                        Err(error) => {
                            self.hub.workflows.finish(&self.hub, &id, None, Some(&format!("{error:#}")), false);
                            self.active_workflow = None;
                        }
                    }
                }
                Some(Queued::BotReply(_)) => {
                    // Replies that came in while the bot worked are one turn, as the user's messages are, those a
                    // network rule holds to the same level: a turn that can't start under a ceiling takes no other
                    // bot's reply down with it.
                    let mut replies: Vec<crate::chat::team::BotReply> = Vec::new();
                    while let Some(Queued::BotReply(next)) = self.queue.front()
                        && replies.first().is_none_or(|first| first.hold() == next.hold())
                    {
                        if let Some(Queued::BotReply(reply)) = self.queue.pop_front() {
                            replies.push(reply);
                        }
                    }
                    let hold = replies.first().map_or(crate::chat::team::Hold::FREE, crate::chat::team::BotReply::hold);
                    self.hub.ceilings.hold(&self.cfg.id, hold);
                    self.enforce_turn_turbo_boundary().await;
                    self.reply_hops = replies.iter().map(crate::chat::team::BotReply::hops).max();
                    let prompt = crate::chat::team::reply_prompt(&replies, hold.access());
                    self.permit_wait_cancelled = false;
                    let result = self.start_turn(main.clone(), &[], &prompt, false, done_tx).await;
                    let started = result.is_ok();
                    let stop_queue = if let Err(e) = result { self.start_error(e, done_tx).await } else { false };
                    // Only once the agent has the prompt (or the turn failed where the user sees it): a host restart
                    // before that relays them again from their notices. From then on a restart resumes the turn: the
                    // one write that takes them also marks it running.
                    // Never mark relayed when cancelled or shut down while waiting for a concurrency permit.
                    if !self.permit_wait_cancelled && !self.shutting_down {
                        let running = (started && self.resumes()).then(|| self.inflight_row(true));
                        crate::chat::team::relayed(&self.hub, &replies, running.as_slice());
                    }
                    if stop_queue {
                        break;
                    }
                }
                Some(Queued::TaskReport(_)) => {
                    // Reports that came in while the bot worked are one turn, as replies are: those at the same
                    // carried level only, so a restricted report never lowers or mixes with an unheld one.
                    let mut reports: Vec<work::Report> = Vec::new();
                    while let Some(Queued::TaskReport(next)) = self.queue.front()
                        && reports.first().is_none_or(|first| first.access() == next.access())
                    {
                        if let Some(Queued::TaskReport(report)) = self.queue.pop_front()
                            && work::may_report_to_foreground(&self.hub, &self.cfg.id, &report)
                        {
                            reports.push(report);
                        }
                    }
                    if reports.is_empty() {
                        continue;
                    }
                    let access = reports.first().map_or(Access::Allow, work::Report::access);
                    self.hub.ceilings.hold(&self.cfg.id, crate::chat::team::Hold::message(access));
                    self.enforce_turn_turbo_boundary().await;
                    self.host_turn = Some(HostTurn::TaskReport);
                    let hops = reports.iter().map(|r| r.hops).max().unwrap_or(0);
                    let prompt = work::report_prompt(&reports);
                    self.reports = reports;
                    match self.start_turn(main.clone(), &[], &prompt, false, done_tx).await {
                        // A task this turn adds carries the chain on.
                        Ok(()) => self.hub.work.answering(&self.cfg.id, hops),
                        Err(e) => {
                            if self.start_error(e, done_tx).await {
                                break;
                            }
                        }
                    }
                }
                Some(Queued::Watchdog(_)) => {
                    let Some(Queued::Watchdog(stuck)) = self.queue.pop_front() else {
                        unreachable!("front is the watchdog's")
                    };
                    // The task ended or was set aside while this waited: nothing is left to look at.
                    let Some((prompt, hops)) = stuck.turn(&self.hub.store, &self.cfg.id) else { continue };
                    self.host_turn = Some(HostTurn::Watchdog);
                    match self.start_turn(main.clone(), &[], &prompt, false, done_tx).await {
                        // A task this turn adds carries the chain on, as a report's turn does.
                        Ok(()) => self.hub.work.answering(&self.cfg.id, hops),
                        Err(e) => {
                            if self.start_error(e, done_tx).await {
                                break;
                            }
                        }
                    }
                }
                Some(Queued::TaskAnswer { .. }) => {
                    let Some(Queued::TaskAnswer { prompt, hops, access, question }) = self.queue.pop_front() else {
                        unreachable!("front is a thread's answer")
                    };
                    self.hub.ceilings.hold(&self.cfg.id, crate::chat::team::Hold::message(access));
                    self.enforce_turn_turbo_boundary().await;
                    self.host_turn = Some(HostTurn::TaskAnswer);
                    self.question = question;
                    match self.start_turn(main.clone(), &[], &prompt, false, done_tx).await {
                        // A task this turn adds carries the chain on, as a report's turn does.
                        Ok(()) => self.hub.work.answering(&self.cfg.id, hops),
                        Err(e) => {
                            if self.start_error(e, done_tx).await {
                                break;
                            }
                        }
                    }
                    // Started by this agent or a fallback one; one that never started closed the question already.
                    if let Some(question) = self.question.as_ref().filter(|_| self.turn.is_some()) {
                        work::ask_chat::taken(&self.hub, question, self.lowered_to());
                    }
                }
                Some(Queued::WorkflowHandoff(_)) => {
                    let Some(Queued::WorkflowHandoff(prompt)) = self.queue.pop_front() else {
                        unreachable!("front is a workflow handoff")
                    };
                    self.host_turn = Some(HostTurn::WorkflowHandoff);
                    if let Err(e) = self.start_turn(main.clone(), &[], &prompt, false, done_tx).await
                        && self.start_error(e, done_tx).await
                    {
                        break;
                    }
                }
                Some(Queued::Prompt { .. }) => {
                    let Some(Queued::Prompt { text, call }) = self.queue.pop_front() else {
                        unreachable!("front is a prompt")
                    };
                    self.host_turn = Some(HostTurn::Opening);
                    self.prompt_call = call;
                    if let Err(e) = self.start_turn(main.clone(), &[], &text, false, done_tx).await
                        && self.start_error(e, done_tx).await
                    {
                        break;
                    }
                }
                Some(Queued::FollowUp(_)) => {
                    let Some(Queued::FollowUp(id)) = self.queue.pop_front() else {
                        unreachable!("front is a follow-up")
                    };
                    match self.hub.routines.begin_follow_up(&self.hub, &self.cfg.id, &id) {
                        Ok(Some(prompt)) => {
                            self.host_turn = Some(HostTurn::FollowUp);
                            if let Err(e) = self.start_turn(main.clone(), &[], &prompt, false, done_tx).await
                                && self.start_error(e, done_tx).await
                            {
                                break;
                            }
                        }
                        // Cancelled while it waited for its turn.
                        Ok(None) => {}
                        Err(error) => {
                            tracing::error!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't begin a follow-up");
                        }
                    }
                }
                Some(Queued::Group(_)) => {
                    let Some(Queued::Group(mut turn)) = self.queue.pop_front() else {
                        unreachable!("front is a group turn")
                    };
                    // A newer message in the room (or Stop) ended the room turn that queued this. A request, a reply
                    // or a thread's question is asked all the same, however long it waited behind another turn.
                    let kind = turn.asked.kind;
                    if !kind.keeps_its_place()
                        && (turn.reply.is_closed()
                            || !self.hub.groups.is_member_current(
                                &turn.lane,
                                turn.epoch,
                                self.cfg.owner(),
                                turn.member_gen,
                            ))
                    {
                        continue;
                    }
                    // A request stopped or answered before its turn began: the room's Stop can get here first.
                    if kind == TurnKind::Request
                        && turn.asked.request.as_deref().is_some_and(|id| !self.hub.team.is_open(id))
                    {
                        crate::analytics::capture(
                            &self.hub,
                            crate::analytics::Event::BotRequestStoppedStarting,
                            serde_json::Map::new(),
                        );
                        continue;
                    }
                    if let Err(error) = crate::chat::group::refresh(&self.hub, &mut turn, self.cfg.owner()) {
                        tracing::warn!(bot = self.cfg.id, error = format!("{error:#}"), "room turn dropped");
                        continue;
                    }
                    if self.cfg.is_group_chat() {
                        let next_ws =
                            turn.remote_workspace.clone().or_else(|| self.hub.remote_workspace_for(&self.cfg.id));
                        self.cfg.remote_group_workspace = next_ws;
                        if self.conn.is_some() && self.launched_remote_workspace != self.cfg.remote_group_workspace {
                            self.restart_before_turn = true;
                        }
                    }
                    let (lane, prompt) = (turn.lane.clone(), turn.prompt.clone());
                    let carries = matches!(
                        kind,
                        TurnKind::Report
                            | TurnKind::Request
                            | TurnKind::Reply
                            | TurnKind::Question
                            | TurnKind::QuestionReply
                    )
                    .then_some(turn.asked.hops);
                    let delivers = turn.asked.delivers.clone();
                    // Another computer's text holds the turn to what its rules allow: what this one was asked with,
                    // and what its conversation's other side may do, whoever the turn answers.
                    let held = crate::chat::team::conversation::ceiling(&self.hub.store, &turn.lane.chat);
                    let access = crate::access::stricter(turn.asked.access, held);
                    if held.is_ceiling() {
                        self.hub.ceilings.set(&self.cfg.id, access);
                    } else {
                        self.hub.ceilings.hold(&self.cfg.id, crate::chat::team::Hold::message(access));
                    }
                    self.enforce_turn_turbo_boundary().await;
                    self.active_group = Some(turn);
                    match self.start_turn(lane, &[], &prompt, false, done_tx).await {
                        // A task such a turn adds carries the chain on, as in the bot's own chat.
                        Ok(()) => {
                            if let Some(entry) = delivers {
                                crate::chat::team::delivered(&self.hub, &entry);
                            }
                            if let Some(hops) = carries {
                                self.hub.work.answering(&self.cfg.id, hops);
                            }
                        }
                        Err(e) => {
                            if self.start_error(e, done_tx).await {
                                break;
                            }
                        }
                    }
                }
                Some(Queued::BotRequest(_)) => {
                    let Some(Queued::BotRequest(mut request)) = self.queue.pop_front() else {
                        unreachable!("front is a bot request")
                    };
                    if self.cfg.is_group_chat() {
                        self.cfg.remote_group_workspace = self.hub.remote_workspace_for(&self.cfg.id);
                        if self.conn.is_some() && self.launched_remote_workspace != self.cfg.remote_group_workspace {
                            self.restart_before_turn = true;
                        }
                    }
                    let prompt = request.prompt().to_owned();
                    self.hub.ceilings.set(&self.cfg.id, request.access());
                    request.mark_started();
                    self.active_request = Some(request);
                    let result = self.start_turn(main.clone(), &[], &prompt, false, done_tx).await;
                    if let Err(e) = result
                        && self.start_error(e, done_tx).await
                    {
                        break;
                    }
                }
                Some(Queued::Compact { .. }) => {
                    let Some(Queued::Compact { idle }) = self.queue.pop_front() else {
                        unreachable!("front is a compaction")
                    };
                    self.start_compaction(idle, done_tx).await;
                }
                Some(Queued::User { .. }) | None => {}
            }
        }
    }

    fn drain_pending_turns_to_queue(&mut self) {
        let mut remaining = std::collections::VecDeque::new();
        while let Some(cmd) = self.pending_cmds.pop_front() {
            match cmd {
                Cmd::FollowUp(id) => self.queue.push_back(Queued::FollowUp(id)),
                Cmd::TaskReport(report) => self.queue.push_back(Queued::TaskReport(report)),
                Cmd::WorkflowStep { step_id } => self.queue.push_back(Queued::WorkflowStep(step_id)),
                Cmd::WorkflowHandoff { prompt } => self.queue.push_back(Queued::WorkflowHandoff(prompt)),
                Cmd::Watchdog(stuck) => {
                    self.queue.retain(|q| !matches!(q, Queued::Watchdog(s) if s.thread() == stuck.thread()));
                    self.queue.push_back(Queued::Watchdog(stuck));
                }
                Cmd::TaskAnswer { prompt, hops, access, question } => {
                    self.queue.push_back(Queued::TaskAnswer { prompt, hops, access, question });
                }
                Cmd::Send { lane, entry_id, mut text } => {
                    if self.cfg.is_thread() || !self.try_decision_message(&lane, &entry_id, &mut text) {
                        self.queue.push_back(Queued::User { lane, entry_id, text });
                    }
                }
                Cmd::Group(turn) => {
                    self.queue.retain(|q| !matches!(q, Queued::Group(g) if g.lane == turn.lane));
                    self.queue.push_back(Queued::Group(turn));
                }
                Cmd::BotRequest(request) if self.cfg.is_group_chat() => {
                    self.queue.push_back(Queued::BotRequest(request));
                }
                // Buffered BotReply commands received while waiting for a permit were never handed to the agent:
                // leave them out of `queue` during `StopAll` so `stop()` does not falsely mark them relayed.
                Cmd::BotReply(_) => {}
                Cmd::Prompt { text, call } => self.queue.push_back(Queued::Prompt { text, call }),
                other => remaining.push_back(other),
            }
        }
        self.pending_cmds = remaining;
    }

    pub(super) async fn handle_permit_cancel(&mut self, cancelled: super::PermitWaitCancelled) -> bool {
        self.permit_wait_cancelled = true;
        self.cancel_unstarted_turn(cancelled.is_shutdown());
        if cancelled.is_stop_all() {
            self.drain_pending_turns_to_queue();
            self.stop().await;
            return true;
        }
        cancelled.is_shutdown()
    }

    fn cancel_unstarted_turn(&mut self, shutdown: bool) {
        self.abandon_taken_handoff();
        if self.turn.is_some() {
            self.report_turn(true, None, "cancelled");
        }
        let had_group = self.active_group.is_some();
        if let Some(step) = self.active_workflow.take() {
            self.routine_deadline = None;
            self.routine_timed_out = false;
            let keep = self.hub.workflows.finish(&self.hub, &step, None, None, true);
            if !keep {
                let slot = crate::workflows::session_slot(&step);
                self.set_session(Some(&slot), None);
            }
        }
        if !self.hub.routines.stopping() {
            work::request_wait::abandon_turn_and_stop_children(&self.hub, &self.cfg.id);
        }
        self.complete_request(Err(crate::chat::team::no_reply::stopped()), true);
        self.complete_group(Err(anyhow!("stopped")));
        if !shutdown && !self.stopped_for_message && !had_group {
            self.stop_notice("Stopped.", "cancelled");
        }
        self.turn_permit = None;
        let _ = self.end_task(|| Outcome::Stopped);
        self.forget_tried();
        self.relay.carried = None;
        self.compacting = None;
        self.raw_prompt = false;
        self.turn = None;
        self.turn_carried = None;
        self.turn_deadline = None;
        self.turn_timed_out = false;
        self.last_progress = None;
        self.turn_silent_timed_out = false;
        self.routine_deadline = None;
        self.routine_timed_out = false;
        self.reply_hops = None;
        self.stop_requested = false;
        self.end_host_turn(false);
        memory::turns::drop_turn(&self.cfg.id);
        self.set_inflight(false);
        self.hub.set_runtime(&self.id(), |r| {
            r.status = BotStatus::Idle;
            r.activity.clear();
            r.started_at = None;
            r.turn_id = None;
            r.lane = None;
            r.message = None;
            r.session = None;
        });
        self.hub.end_turn(&self.cfg.id);
        work::wake_waiting_bots(&self.hub);
    }

    fn fail_unstarted_workflow(&mut self, step_id: &str, error: &anyhow::Error) {
        if self.turn.is_some() {
            self.report_turn(false, Some(error), "start_failed");
        }
        self.turn_permit = None;
        self.routine_deadline = None;
        self.routine_timed_out = false;
        let keep = self.hub.workflows.finish(&self.hub, step_id, None, Some(&format!("{error:#}")), false);
        if !keep {
            let slot = crate::workflows::session_slot(step_id);
            self.set_session(Some(&slot), None);
        }
        self.active_workflow = None;
        self.forget_tried();
        self.relay.carried = None;
        self.turn = None;
        self.turn_carried = None;
        self.turn_deadline = None;
        self.turn_timed_out = false;
        self.last_progress = None;
        self.turn_silent_timed_out = false;
        self.reply_hops = None;
        self.end_host_turn(false);
        memory::turns::drop_turn(&self.cfg.id);
        self.set_inflight(false);
        self.hub.set_runtime(&self.id(), |r| {
            r.status = BotStatus::Failed;
            r.activity = "Couldn't start".into();
            r.started_at = None;
            r.turn_id = None;
            r.lane = None;
            r.message = None;
            r.session = None;
        });
        self.hub.end_turn(&self.cfg.id);
        work::wake_waiting_bots(&self.hub);
    }

    pub(super) fn start_failed(&mut self, e: &anyhow::Error) {
        self.abandon_taken_handoff();
        if self.turn.is_some() {
            self.report_turn(false, Some(e), "start_failed");
        }
        work::request_wait::abandon_turn_and_stop_children(&self.hub, &self.cfg.id);
        self.complete_request(Err(crate::chat::team::no_reply::not_started(format_args!("{e:#}"))), false);
        self.complete_group(Err(anyhow!("couldn't start: {e:#}")));
        if !self.invite_sign_in(e) {
            // `{:#}` keeps the reason ("starting `npx …`: EACCES"), not just "agent process exited".
            self.failure_notice(e, &format!("Couldn't start the agent: {e:#}"), "start_failed");
        }
        self.turn_permit = None;
        let cant_hold = self.cfg.is_thread()
            && self.hub.ceilings.held(&self.cfg.id).is_from_message()
            && crate::agent::fallback::reason::of(e) == Some(crate::agent::fallback::Reason::ModeMissing);
        let goes_on = if cant_hold {
            let entries = std::mem::take(&mut self.turn_all_entries);
            let idle = self.queue.is_empty()
                && !self.runs_in_background()
                && self.open_card.is_none()
                && !work::ask_chat::waits(&self.hub, &self.cfg.id);
            work::peer::cant_hold(&self.hub, &self.cfg, &entries, idle);
            None
        } else {
            self.end_task(|| Outcome::start_failed(e))
        };
        self.forget_tried();
        // What the chain carried in (a recap, a takeover) was this turn's; the user's handoff waits for the next.
        self.relay.carried = None;
        self.turn = None;
        self.turn_carried = None;
        self.turn_deadline = None;
        self.turn_timed_out = false;
        self.last_progress = None;
        self.turn_silent_timed_out = false;
        self.reply_hops = None;
        self.end_host_turn(false);
        memory::turns::drop_turn(&self.cfg.id);
        self.set_inflight(false);
        let needs = self.needs_after(goes_on.as_ref());
        self.hub.set_runtime(&self.id(), |r| {
            r.status = if needs.is_some() {
                BotStatus::NeedsYou
            } else if cant_hold {
                BotStatus::Idle
            } else {
                BotStatus::Failed
            };
            r.activity = needs.unwrap_or_else(|| if cant_hold { String::new() } else { "Couldn't start".into() });
            r.started_at = None;
            r.turn_id = None;
            r.lane = None;
            r.message = None;
            r.session = None;
        });
        self.wait_for_sign_in(goes_on.as_ref());
        self.hub.end_turn(&self.cfg.id);
        work::wake_waiting_bots(&self.hub);
    }

    /// The host-started turn is over; what it was, for the turn's end to act on. `answered`: the agent ended it
    /// with a reply of its own.
    pub(super) fn end_host_turn(&mut self, answered: bool) -> Option<HostTurn> {
        let ended = self.host_turn.take();
        let question = self.question.take();
        match ended {
            Some(HostTurn::FollowUp) => self.hub.routines.end_follow_up(&self.cfg.id),
            Some(HostTurn::TaskReport) => self.reports_over(answered),
            // One that ended by itself may still answer in a later turn (it asked the user first).
            Some(HostTurn::TaskAnswer) if !answered => {
                if let Some(question) = question {
                    work::ask_chat::unheard(&self.hub, &question);
                }
            }
            Some(HostTurn::Opening | HostTurn::Watchdog | HostTurn::TaskAnswer | HostTurn::WorkflowHandoff) | None => {}
        }
        ended
    }

    /// The turn for the tasks' reports is over. Unanswered (stopped, failed, never started), they show in the chat
    /// as they came, so what a thread found isn't lost with the turn.
    fn reports_over(&mut self, answered: bool) {
        let reports = std::mem::take(&mut self.reports);
        if !answered {
            for report in &reports {
                self.notice(&work::report_notice(report), NoticeStyle::Info);
            }
        }
        work::reported(&self.hub, &self.cfg.id, &reports);
    }

    /// The turn is over, however it ended (or never began): a thread's task says how and its bot gets the report;
    /// the tasks a bot added in the turn may start. Whether the thread's task goes on with what the turn left running
    /// instead, which then stays as it is ([`work::finished`]).
    pub(super) fn turn_over(&mut self, outcome: Outcome) -> bool {
        if self.cfg.is_thread() {
            let goes_on = work::finished(&self.hub, &self.cfg, outcome);
            if !goes_on {
                // Its task's next round begins from what runs then.
                self.detached_before = None;
            }
            goes_on
        } else {
            work::turn_over(&self.hub, &self.cfg.id, matches!(outcome, Outcome::Stopped));
            false
        }
    }

    pub(super) fn complete_request(&mut self, result: Result<String>, cancelled: bool) {
        if let Some(request) = self.active_request.take() {
            request.complete_outcome(result, cancelled);
        }
    }

    pub(super) fn complete_group(&mut self, result: Result<Option<String>>) {
        if let Some(turn) = self.active_group.take() {
            self.hub.work.answered(&self.cfg.id);
            let card_open = self.open_card.is_some();
            // A request whose turn still waits here is answered by that turn, not by this one's end.
            let waiting: Vec<&str> = self
                .queue
                .iter()
                .filter_map(|queued| match queued {
                    Queued::Group(group) => group.asked.request.as_deref(),
                    _ => None,
                })
                .collect();
            let owner = self.cfg.owner();
            crate::chat::team::conversation::turn_ended(&self.hub, owner, &turn, &result, card_open, &waiting);
            let _ = turn.reply.send(result);
        }
    }

    /// Grok Bot's upgrade resume: the previous host process stopped mid-turn, so
    /// the agent is told, in the same session, to finish without redoing steps.
    pub(super) async fn resume_interrupted(&mut self, lane: Lane, done_tx: &mpsc::UnboundedSender<Done>) {
        let inflight = Inflight::load(&self.hub.store, &self.cfg.id);
        let follow_up = inflight.and_then(|turn| turn.follow_up);
        let hold = inflight.and_then(|turn| turn.hold);
        self.set_inflight(false);
        if self.session_id.is_none() {
            self.turn_over(Outcome::Failed(Failure::Restart, work::CUT_OFF.into()));
            return;
        }
        if let Some(hold) = hold {
            self.turn_carried = Some(hold);
            self.hub.ceilings.hold(&self.cfg.id, hold);
        }
        let prompt = if let Some(chain) = follow_up {
            // Still the follow-up's turn: a `(pass)` stays silent and alerts no one, and a follow-up it sets
            // continues the chain it was in.
            self.host_turn = Some(HostTurn::FollowUp);
            self.hub.routines.resume_follow_up(&self.cfg.id, chain);
            prompt::note(
                NoteKind::Restart,
                &format!(
                    "{RESUME_PROMPT} This is still the follow-up you set for yourself. If there is nothing worth telling the user yet, return exactly (pass)."
                ),
            )
        } else {
            prompt::note(NoteKind::Restart, RESUME_PROMPT)
        };
        let cut_off = self.kept_turn();
        match self.start_turn(lane.clone(), &[], &prompt, true, done_tx).await {
            // Still the cut-off turn's messages: it moves on as it would have.
            Ok(()) if self.turn.is_some() => self.relay_restored(&lane, cut_off),
            Ok(()) => {}
            // It couldn't start: the cut-off turn is restored all the same, so the chain can still move it on.
            Err(e) => {
                if let Some(cancelled) = e.downcast_ref::<super::PermitWaitCancelled>() {
                    self.handle_permit_cancel(*cancelled).await;
                } else {
                    self.relay_restored(&lane, cut_off);
                    self.start_error(e, done_tx).await;
                }
            }
        }
    }

    /// Whether a host restart resumes the turn starting now. A room turn isn't (the room that waited is gone). Nor is a call's
    /// opening (the call is over). A reply turn is, and so is a follow-up, which is gone from the list by now. A turn
    /// held by its thread's level or a message's is resumed held (`Inflight::hold`); one under a conversation/network
    /// rule isn't. Nor is a workflow step: its run doesn't outlive the host.
    pub(super) fn resumes(&self) -> bool {
        self.active_request.is_none()
            && !self.hub.ceilings.held(&self.cfg.id).conversation
            && self.active_group.is_none()
            && self.host_turn.is_none_or(HostTurn::resumed)
            && self.active_workflow.is_none()
    }

    /// Marks a turn in the bot's own chat as running across host restarts (see [`Self::resume_interrupted`]); a
    /// follow-up's turn is marked as one, with its place in its chain, and a held turn keeps its hold.
    pub(super) fn set_inflight(&self, on: bool) {
        let (key, mark) = self.inflight_row(on);
        if let Err(error) = self.hub.store.kv_set(&key, &mark) {
            tracing::warn!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't record the running turn");
        }
    }

    /// The kv row [`Self::set_inflight`] saves, for a write that saves it with others.
    pub(super) fn inflight_row(&self, on: bool) -> (String, String) {
        let turn = on.then(|| {
            let follow_up = (self.host_turn == Some(HostTurn::FollowUp))
                .then(|| self.hub.routines.follow_up_chain(&self.cfg.id).unwrap_or(0));
            let held = self.hub.ceilings.held(&self.cfg.id);
            let hold = held.access().is_ceiling().then_some(held);
            Inflight { started: now_ms(), follow_up, hold }
        });
        Inflight::row(&self.cfg.id, turn)
    }
}

/// Extracts the next user-message batch ahead of lower-priority background turns
/// (`BotReply`, `TaskReport`, `TaskAnswer`, `Watchdog`, `FollowUp`, `WorkflowStep`, `Group`, etc.).
///
/// - Any `Queued::Compact` acts as a barrier: a compaction that is due runs before any user messages
///   queued behind it (matching `steer::put_first`).
/// - Otherwise, if any `Queued::User` waits before the first `Queued::Compact` in `queue`, takes the
///   first `Queued::User`'s lane and drains every `Queued::User` in that lane up to the first
///   `Queued::Compact` or `Queued::User` of a different lane, preserving strict FIFO order among user
///   messages and strict FIFO order among all remaining non-user items without ever mixing user input
///   with `BotReply` or other background turns.
fn entry_hold_in(
    store: &crate::store::Store,
    cfg: &crate::store::BotConfig,
    entry_id: &str,
) -> crate::chat::team::Hold {
    if !cfg.is_thread() || cfg.is_group_chat() {
        return crate::chat::team::Hold::FREE;
    }
    let by = work::external::of_thread(store, cfg);
    let entry = store.entry(entry_id);
    work::level::hold(by.as_ref(), entry.iter().map(|e| &e.data))
}

fn pop_priority_user_batch_with(
    queue: &mut std::collections::VecDeque<Queued>,
    mut hold_of: impl FnMut(&str) -> crate::chat::team::Hold,
) -> Option<(Lane, Vec<(String, String)>)> {
    let (first_user_lane, first_hold) =
        queue.iter().take_while(|q| !matches!(q, Queued::Compact { .. })).find_map(|q| match q {
            Queued::User { lane, entry_id, .. } => Some((lane.clone(), hold_of(entry_id))),
            _ => None,
        })?;
    let mut batch = Vec::new();
    let mut rest = std::collections::VecDeque::with_capacity(queue.len());
    let mut stopped = false;
    while let Some(item) = queue.pop_front() {
        match item {
            Queued::Compact { .. } => {
                stopped = true;
                rest.push_back(item);
            }
            Queued::User { lane, entry_id, text }
                if !stopped && lane == first_user_lane && hold_of(&entry_id) == first_hold =>
            {
                batch.push((entry_id, text));
            }
            Queued::User { lane, entry_id, text } => {
                stopped = true;
                rest.push_back(Queued::User { lane, entry_id, text });
            }
            other => rest.push_back(other),
        }
    }
    *queue = rest;
    Some((first_user_lane, batch))
}

#[cfg(test)]
fn pop_priority_user_batch(queue: &mut std::collections::VecDeque<Queued>) -> Option<(Lane, Vec<(String, String)>)> {
    pop_priority_user_batch_with(queue, |_| crate::chat::team::Hold::FREE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::bot::{BotHandle, Reacted, Seg, launch};
    use crate::agent::bot::{synthetic_antigravity_quota_end, synthetic_cursor_end};
    use crate::chat::calls::context::tests::{bot, hub};
    use serde_json::json;

    #[test]
    fn cursor_retriable_cancel_end_turn_routes_to_fallback_without_clearing_rest() {
        let done = Ok(json!({"stopReason": "end_turn"}));
        let text = "Error: RetriableError: [canceled] http/2 stream closed with error code CANCEL (0x8)";
        let error = synthetic_cursor_end(&done, false, "cursor", false, Some(text))
            .expect("the exact Cursor retriable cancel text is a synthetic error");
        let rpc = error.downcast_ref::<codync_agent::acp::RpcError>().expect("rpc error");
        assert_eq!(rpc.kind.as_deref(), Some("overloaded"));
        let hub = hub();
        let login = crate::agent::fallback::login::key("cursor", None, None);
        hub.store.kv_set("rest.cursor", "{\"until\":9999999999999,\"reason\":\"overloaded\",\"failures\":1}").unwrap();
        assert!(crate::agent::fallback::rest::get(&hub.store, &login, 0).is_some(), "rest stays until fall_back acts");
        assert!(synthetic_cursor_end(&done, false, "cursor", true, Some(text)).is_none(), "a tool was used");
        assert!(
            synthetic_cursor_end(&done, false, "cursor", false, Some("I explain Error: RetriableError: ...\n```\n"))
                .is_none(),
            "a real answer with a code block is not a failure"
        );
    }

    #[test]
    fn antigravity_quota_warning_end_turn_routes_to_usage_limit_fallback() {
        let done = Ok(json!({"stopReason": "end_turn"}));
        let third_party = "\n⚠ Third-party quota reached. Please switch to Gemini models or upgrade your subscription to increase your limits. Resets in 7h30m50s.\n";
        let individual = "\n⚠ Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 3h41m52s.\n";

        for (text, expected_ms) in
            [(third_party, (7 * 3_600 + 30 * 60 + 50) * 1_000), (individual, (3 * 3_600 + 41 * 60 + 52) * 1_000)]
        {
            let error = synthetic_antigravity_quota_end(&done, false, "antigravity", false, Some(text))
                .expect("antigravity quota end_turn warning must route to fallback");
            let rpc = error.downcast_ref::<codync_agent::acp::RpcError>().expect("rpc error");
            assert_eq!(rpc.code, codync_agent::acp::INTERNAL_ERROR);
            assert_eq!(rpc.kind.as_deref(), Some("usage_limit_exceeded"));
            assert_eq!(crate::agent::fallback::reason::of(&error), Some(crate::agent::fallback::Reason::UsageLimit));
            assert_eq!(
                crate::agent::fallback::reason::parse_resets_at(&error.to_string(), 1_000),
                Some(1_000 + expected_ms)
            );
        }

        // Variation selector U+FE0F without Resets in, non-⚠ quota prefix + Resets in, and generic ⚠ quota reached + Resets in.
        for text in [
            "\u{26A0}\u{FE0F} Individual quota reached. Please upgrade your subscription.",
            "Third-party quota reached. Resets in 15m.",
            "⚠ Team quota reached. Please contact admin. Resets in 2h10m.",
        ] {
            let error = synthetic_antigravity_quota_end(&done, false, "antigravity", false, Some(text))
                .expect("variant quota notice should match");
            let rpc = error.downcast_ref::<codync_agent::acp::RpcError>().expect("rpc error");
            assert_eq!(rpc.kind.as_deref(), Some("usage_limit_exceeded"));
        }

        // Negative guards: must not trigger false positives.
        assert!(synthetic_antigravity_quota_end(&done, true, "antigravity", false, Some(third_party)).is_none());
        assert!(synthetic_antigravity_quota_end(&done, false, "claude", false, Some(third_party)).is_none());
        assert!(synthetic_antigravity_quota_end(&done, false, "cursor", false, Some(third_party)).is_none());
        assert!(synthetic_antigravity_quota_end(&done, false, "antigravity", true, Some(third_party)).is_none());
        for other_stop in ["cancelled", "refusal", "max_tokens"] {
            let other = Ok(json!({"stopReason": other_stop}));
            assert!(
                synthetic_antigravity_quota_end(&other, false, "antigravity", false, Some(third_party)).is_none(),
                "{other_stop} must not trigger synthetic end"
            );
        }
        let long_text = format!("⚠ Individual quota reached. {}", "x".repeat(600));
        assert!(synthetic_antigravity_quota_end(&done, false, "antigravity", false, Some(&long_text)).is_none());
        assert!(
            synthetic_antigravity_quota_end(
                &done,
                false,
                "antigravity",
                false,
                Some("⚠ Third-party quota reached.\n```\nexample\n```")
            )
            .is_none()
        );
        assert!(
            synthetic_antigravity_quota_end(
                &done,
                false,
                "antigravity",
                false,
                Some("When Antigravity hits a limit it prints: ⚠ Third-party quota reached. Resets in 7h30m50s.")
            )
            .is_none()
        );
        assert!(
            synthetic_antigravity_quota_end(
                &done,
                false,
                "antigravity",
                false,
                Some("⚠ Warning: disk usage is above 90%.")
            )
            .is_none()
        );
        assert!(
            synthetic_antigravity_quota_end(
                &done,
                false,
                "antigravity",
                false,
                Some("Individual quota reached can happen if you run many jobs.")
            )
            .is_none()
        );
    }

    #[test]
    fn no_text_opt_in_retries_once_and_lost_never_falls_back() {
        let hub = hub();
        assert!(!super::super::no_text_fallback_enabled(&hub.store), "off by default");
        hub.store.kv_set("fallback.no_text", "on").unwrap();
        assert!(super::super::no_text_fallback_enabled(&hub.store));
        let lost = anyhow::anyhow!("lost");
        assert!(
            crate::agent::fallback::reason::of(&lost).is_none(),
            "Failure::Lost-like text is not a fallback reason"
        );
        let transient = codync_agent::acp::Failure::error(
            codync_agent::acp::FailureKind::Exited,
            "Internal error (IncompleteRead(0 bytes read))",
        );
        assert!(super::super::is_transient_start_error(&transient), "a transient start error is retryable");
        assert_eq!(super::super::MAX_TRANSIENT_START_RETRIES, 1, "bounded to one retry");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reconfigure_timeout_does_not_freeze_actor_loop() {
        crate::agent::init_runtime();
        let hub = hub();
        let mut cfg = bot("b-reconf", "Reconf", "/tmp");
        cfg.mode = Some("default".into());
        hub.store.save_bot(&cfg).expect("bot saved");

        let python = "python3";
        let script = r#"
import json, sys, time
for line in sys.stdin:
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"agentInfo":{"name":"Codex","version":"1.0"}}}) + "\n")
        sys.stdout.flush()
    elif m == "session/new":
        sys.stdout.write(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"s1","modes":{"currentModeId":"default","availableModes":[{"id":"default","name":"Default"},{"id":"auto","name":"Auto"}]}}}) + "\n")
        sys.stdout.flush()
    elif m in ("session/set_mode", "session/set_config_option"):
        # Intentionally stall forever without answering to simulate a frozen agent process.
        time.sleep(30)
"#;
        let dir = std::env::temp_dir().join(format!("codync-reconf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let script_path = dir.join("stalled_acp.py");
        std::fs::write(&script_path, script).expect("write test agent");
        let command = format!("{python} -u {}", script_path.display());
        let mut conn = launch::start_agent(
            "codex",
            codync_agent::backends::Server::Cli,
            &command,
            "/tmp",
            &[],
            Duration::from_secs(10),
            launch::Background::Unreported,
        )
        .await
        .expect("agent started");
        let new_res =
            conn.acp.request("session/new", json!({"cwd": "/tmp", "mcpServers": []})).await.expect("session/new");
        let sid = new_res["sessionId"].as_str().expect("sessionId").to_owned();
        conn.modes
            .insert(sid.clone(), codync_agent::modes::Modes::from_session(&new_res, "codex").expect("modes parsed"));

        let (tx, rx) = mpsc::unbounded_channel();
        let actor = Actor {
            hub: hub.clone(),
            base: cfg.clone(),
            cfg: cfg.clone(),
            conn: Some(conn),
            session_id: Some(sid.clone()),
            run_sessions: std::collections::HashMap::new(),
            lane: Lane::main(&cfg.id),
            turn_session: Some(sid),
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
            unfiled: crate::agent::bot::codex_section::Unfiled::default(),
            profile_resend: std::collections::HashSet::new(),
            compacting: None,
            raw_prompt: false,
            handoff: None,
            handoff_card: None,
            pending_session: None,
            handoff_tx: None,
            compaction_notice: None,
            dreamer: mpsc::unbounded_channel().0,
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
            turn: Some(1),
            queue: std::collections::VecDeque::new(),
            steers_in_flight: std::collections::HashMap::new(),
            held_done: None,
            joined_failure: None,
            task_source: work::Source::Bot,
            turn_carried: None,
            reply_hops: None,
            host_turn: None,
            question: None,
            reports: Vec::new(),
            prompt_call: None,
            seg: Seg::None,
            tools: std::collections::HashMap::new(),
            detached_before: None,
            agent_turn: None,
            done_tx: None,
            plan_entry: None,
            last_text: None,
            turn_notes: Vec::new(),
            sent: Vec::new(),
            reacted: Reacted::No,
            joined: false,
            unheard: Vec::new(),
            files: crate::agent::bot::files::FileShares::default(),
            perms: std::collections::HashMap::new(),
            asked: std::collections::HashMap::new(),
            open_card: None,
            stop_requested: false,
            prompt_sent: None,
            stopped_for_message: false,
            cancel_deadline: None,
            heard: Instant::now(),
            exit_tail: None,
            agent_error: None,
            agent_text: String::new(),
            refusal_mentions_limit: false,
            restart_before_turn: false,
            restart_when_free: false,
            restart_after_turn: false,
            launched_remote_workspace: None,
            fast_support: codync_agent::config::FastModeSupport::default(),
            idle_checked: Instant::now(),
            own_turn_due: None,
            detached_checked: Instant::now(),
            relay: crate::agent::bot::fallback::Relay::default(),
            prompt_id: None,
            turn_permit: None,
            cmd_rx: None,
            pending_cmds: std::collections::VecDeque::new(),
            shutting_down: false,
            defer_queue_start: false,
            permit_wait_cancelled: false,
            switch_timeout_override: Some(Duration::from_millis(200)),
            turn_turbo: false,
            rewinding: None,
        };
        let handle = BotHandle { tx: tx.clone(), task: tokio::spawn(actor.run(rx, None, None)) };

        let mut updated = cfg.clone();
        updated.mode = Some("auto".into());
        tx.send(Cmd::Reconfigure(Box::new(updated))).expect("send Reconfigure");
        // Send a subsequent command immediately; the actor loop must recover past SWITCH_TIMEOUT and process it.
        tx.send(Cmd::Shutdown).expect("send Shutdown");

        tokio::time::timeout(Duration::from_secs(5), handle.task)
            .await
            .expect("actor loop must not freeze on stalled Reconfigure")
            .expect("actor task joined");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stop_and_shutdown_cancel_actor_waiting_for_governor_permit_immediately() {
        let dir = std::env::temp_dir().join(format!("codync-permit-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("open store");
        let hub = crate::hub::Hub::new(
            store,
            "permit-cancel-test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).expect("identity"),
            "test".into(),
            0,
        );
        let cfg = bot("b-wait", "Waiter", dir.to_str().unwrap());
        hub.store.save_bot(&cfg).expect("save bot");
        hub.spawn_bot(cfg.clone());

        let cap = hub.concurrency.status().auto_budget;
        let mut held = Vec::new();
        for _ in 0..cap {
            held.push(
                hub.concurrency
                    .acquire(
                        crate::concurrency::Priority::P0Foreground,
                        crate::concurrency::WorkIsolation::ReadOnlyOrChat,
                    )
                    .await,
            );
        }
        assert_eq!(hub.concurrency.status().active_count, cap);

        let lane = Lane::main(&cfg.id);
        let e1 =
            hub.store.insert_entry(&lane, crate::store::EntryKind::User, 1, &json!({"text": "first"})).expect("e1");
        hub.send_cmd(&cfg.id, Cmd::Send { lane: lane.clone(), entry_id: e1.id, text: "first".into() })
            .expect("send e1");

        tokio::time::timeout(Duration::from_secs(2), async {
            while hub.concurrency.status().waiting_count < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("actor enters permit wait");

        // 1. Cmd::Stop interrupts permit wait immediately and settles runtime to Idle.
        hub.send_cmd(&cfg.id, Cmd::Stop).expect("send stop");
        tokio::time::timeout(Duration::from_secs(1), async {
            while hub.concurrency.status().waiting_count > 0 || hub.runtime(&cfg.id).status != BotStatus::Idle {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Cmd::Stop must cancel permit wait immediately");

        // 2. Hub::shutdown interrupts permit wait immediately without waiting for the 5s shutdown timeout.
        let e2 =
            hub.store.insert_entry(&lane, crate::store::EntryKind::User, 2, &json!({"text": "second"})).expect("e2");
        hub.send_cmd(&cfg.id, Cmd::Send { lane, entry_id: e2.id, text: "second".into() }).expect("send e2");
        tokio::time::timeout(Duration::from_secs(2), async {
            while hub.concurrency.status().waiting_count < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("actor enters second permit wait");

        tokio::time::timeout(Duration::from_secs(1), hub.shutdown())
            .await
            .expect("shutdown must cancel permit wait promptly without hitting 5s timeout");
        assert_eq!(hub.concurrency.status().waiting_count, 0);
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn workflow_step_cancelled_or_shutdown_while_waiting_for_permit_settles_without_hanging() {
        let dir = std::env::temp_dir().join(format!("codync-wf-permit-cancel-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("open store");
        let hub = crate::hub::Hub::new(
            store,
            "wf-permit-cancel-test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).expect("identity"),
            "test".into(),
            0,
        );
        let cfg = bot("b-wf", "WorkflowBot", dir.to_str().unwrap());
        hub.store.save_bot(&cfg).expect("save bot");
        hub.spawn_bot(cfg.clone());

        let graph: crate::workflows::Graph = serde_json::from_value(json!({
            "nodes": [
                {
                    "id": "n1",
                    "kind": "trigger",
                    "at": {"x": 0.0, "y": 0.0},
                    "fields": {"trigger": "manual"}
                },
                {
                    "id": "n2",
                    "kind": "agent",
                    "at": {"x": 100.0, "y": 0.0},
                    "fields": {"botId": "b-wf", "task": "Run step"}
                }
            ],
            "edges": [
                {"id": "edge1", "from": "n1", "to": "n2", "type": "text"}
            ],
            "strokes": []
        }))
        .expect("valid graph");
        let created = hub.workflows.create(&hub, "CancelTest", Some(graph), None, None, None).expect("create wf");
        let wf_id = created["workflow"]["id"].as_str().expect("wf id").to_owned();

        let cap = hub.concurrency.status().auto_budget;
        let mut held = Vec::new();
        for _ in 0..cap {
            held.push(
                hub.concurrency
                    .acquire(
                        crate::concurrency::Priority::P0Foreground,
                        crate::concurrency::WorkIsolation::ReadOnlyOrChat,
                    )
                    .await,
            );
        }

        let agent_step_id = |detail: &serde_json::Value| -> String {
            detail["run"]["steps"]
                .as_array()
                .and_then(|steps| steps.iter().find(|s| s["kind"] == "agent"))
                .and_then(|s| s["id"].as_str())
                .expect("agent step id")
                .to_owned()
        };

        // 1. WorkflowStop cancels active step waiting on permit and settles workflow_steps to `stopped`.
        let run1 = crate::workflows::start_run(&hub, &wf_id, "req-wf-1", None, "go").expect("start run 1");
        let step1 = agent_step_id(&run1);
        tokio::time::timeout(Duration::from_secs(2), async {
            while hub.concurrency.status().waiting_count < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("workflow step enters permit wait");

        hub.send_cmd(&cfg.id, Cmd::WorkflowStop { step_id: step1.clone() }).expect("send WorkflowStop");
        let step_status = |id: &str| -> String {
            hub.store
                .with_immediate(|tx| {
                    Ok(tx.query_row("SELECT status FROM workflow_steps WHERE id = ?1", [id], |r| {
                        r.get::<_, String>(0)
                    })?)
                })
                .expect("query step status")
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            while hub.concurrency.status().waiting_count > 0
                || hub.runtime(&cfg.id).status != BotStatus::Idle
                || step_status(&step1) == "running"
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("WorkflowStop must settle step waiting for permit without hanging");
        assert_eq!(step_status(&step1), "stopped");

        // 2. Hub::shutdown also settles an active WorkflowStep waiting on permit cleanly.
        let run2 = crate::workflows::start_run(&hub, &wf_id, "req-wf-2", None, "go").expect("start run 2");
        let step2 = agent_step_id(&run2);
        tokio::time::timeout(Duration::from_secs(2), async {
            while hub.concurrency.status().waiting_count < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("second workflow step enters permit wait");

        tokio::time::timeout(Duration::from_secs(1), hub.shutdown())
            .await
            .expect("shutdown must cancel workflow step permit wait promptly");
        assert_eq!(hub.concurrency.status().waiting_count, 0);
        assert_eq!(step_status(&step2), "stopped");
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pending_cmds_drain_applies_workflow_stop_before_starting_next_buffered_step() {
        let dir = std::env::temp_dir().join(format!("codync-wf-pending-stop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("open store");
        let hub = crate::hub::Hub::new(
            store,
            "wf-pending-stop-test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).expect("identity"),
            "test".into(),
            0,
        );
        let cfg = bot("b-wf-drain", "WorkflowDrainBot", dir.to_str().unwrap());
        hub.store.save_bot(&cfg).expect("save bot");
        hub.spawn_bot(cfg.clone());

        let graph: crate::workflows::Graph = serde_json::from_value(json!({
            "nodes": [
                {"id": "n1", "kind": "trigger", "at": {"x": 0.0, "y": 0.0}, "fields": {"trigger": "manual"}},
                {"id": "n2", "kind": "agent", "at": {"x": 100.0, "y": 0.0}, "fields": {"botId": "b-wf-drain", "task": "Run"}}
            ],
            "edges": [{"id": "edge1", "from": "n1", "to": "n2", "type": "text"}],
            "strokes": []
        }))
        .expect("valid graph");
        let created1 =
            hub.workflows.create(&hub, "DrainStopTest1", Some(graph.clone()), None, None, None).expect("create wf1");
        let wf1_id = created1["workflow"]["id"].as_str().expect("wf1 id").to_owned();
        let created2 = hub.workflows.create(&hub, "DrainStopTest2", Some(graph), None, None, None).expect("create wf2");
        let wf2_id = created2["workflow"]["id"].as_str().expect("wf2 id").to_owned();

        let cap = hub.concurrency.status().auto_budget;
        let mut held = Vec::new();
        for _ in 0..cap {
            held.push(
                hub.concurrency
                    .acquire(
                        crate::concurrency::Priority::P0Foreground,
                        crate::concurrency::WorkIsolation::ReadOnlyOrChat,
                    )
                    .await,
            );
        }

        let agent_step_id = |detail: &serde_json::Value| -> String {
            detail["run"]["steps"]
                .as_array()
                .and_then(|steps| steps.iter().find(|s| s["kind"] == "agent"))
                .and_then(|s| s["id"].as_str())
                .expect("agent step id")
                .to_owned()
        };
        let step_status = |id: &str| -> String {
            hub.store
                .with_immediate(|tx| {
                    Ok(tx.query_row("SELECT status FROM workflow_steps WHERE id = ?1", [id], |r| {
                        r.get::<_, String>(0)
                    })?)
                })
                .expect("query step status")
        };

        let run1 = crate::workflows::start_run(&hub, &wf1_id, "req-drain-1", None, "go").expect("start run 1");
        let step1 = agent_step_id(&run1);
        tokio::time::timeout(Duration::from_secs(2), async {
            while hub.concurrency.status().waiting_count < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("step1 enters permit wait");

        // While step1 is blocked in acquire_turn_permit(), queue step2, then stop step2, then stop step1.
        let run2 = crate::workflows::start_run(&hub, &wf2_id, "req-drain-2", None, "go").expect("start run 2");
        let step2 = agent_step_id(&run2);
        hub.send_cmd(&cfg.id, Cmd::WorkflowStop { step_id: step2.clone() }).expect("stop step2");
        hub.send_cmd(&cfg.id, Cmd::WorkflowStop { step_id: step1.clone() }).expect("stop step1");

        // While all permits remain held, BOTH steps must settle immediately and waiting_count must drop to 0.
        tokio::time::timeout(Duration::from_secs(1), async {
            while hub.concurrency.status().waiting_count > 0
                || hub.runtime(&cfg.id).status != BotStatus::Idle
                || step_status(&step1) == "running"
                || step_status(&step2) == "running"
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both step1 and buffered step2 must cancel without waiting on permit");
        assert_eq!(step_status(&step1), "stopped");
        assert_eq!(step_status(&step2), "stopped");

        // Releasing slots must not wake or start step2.
        drop(held);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(step_status(&step2), "stopped");

        tokio::time::timeout(Duration::from_secs(1), hub.shutdown()).await.expect("shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn acquire_turn_permit_honors_pending_cancel_and_shutdown() {
        let dir = std::env::temp_dir().join(format!("codync-pending-permit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("open store");
        let hub = crate::hub::Hub::new(
            store,
            "pending-permit-test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).expect("identity"),
            "test".into(),
            0,
        );
        let cfg = bot("b-pend", "PendingBot", dir.to_str().unwrap());
        let (dreamer, _) = mpsc::unbounded_channel();
        let make_actor = || Actor {
            hub: hub.clone(),
            base: cfg.clone(),
            cfg: cfg.clone(),
            conn: None,
            session_id: None,
            run_sessions: std::collections::HashMap::new(),
            lane: Lane::main(&cfg.id),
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
            unfiled: crate::agent::bot::codex_section::Unfiled::default(),
            profile_resend: std::collections::HashSet::new(),
            compacting: None,
            raw_prompt: false,
            handoff: None,
            handoff_card: None,
            pending_session: None,
            handoff_tx: None,
            compaction_notice: None,
            dreamer: dreamer.clone(),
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
            task_source: work::Source::Bot,
            turn_carried: None,
            reply_hops: None,
            host_turn: None,
            question: None,
            reports: Vec::new(),
            prompt_call: None,
            seg: Seg::None,
            tools: std::collections::HashMap::new(),
            detached_before: None,
            agent_turn: None,
            done_tx: None,
            plan_entry: None,
            last_text: None,
            turn_notes: Vec::new(),
            sent: Vec::new(),
            reacted: Reacted::No,
            joined: false,
            unheard: Vec::new(),
            files: crate::agent::bot::files::FileShares::default(),
            perms: std::collections::HashMap::new(),
            asked: std::collections::HashMap::new(),
            open_card: None,
            stop_requested: false,
            prompt_sent: None,
            stopped_for_message: false,
            cancel_deadline: None,
            heard: Instant::now(),
            exit_tail: None,
            agent_error: None,
            agent_text: String::new(),
            refusal_mentions_limit: false,
            restart_before_turn: false,
            restart_when_free: false,
            restart_after_turn: false,
            launched_remote_workspace: None,
            fast_support: codync_agent::config::FastModeSupport::default(),
            idle_checked: Instant::now(),
            own_turn_due: None,
            detached_checked: Instant::now(),
            relay: crate::agent::bot::fallback::Relay::default(),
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
        };

        let mut actor = make_actor();
        actor.active_workflow = Some("step-pending".into());
        actor.pending_cmds.push_back(Cmd::WorkflowStop { step_id: "step-pending".into() });
        let err = actor.acquire_turn_permit().await.expect_err("pending WorkflowStop cancels immediately");
        let cancelled = err.downcast_ref::<crate::agent::bot::PermitWaitCancelled>().expect("PermitWaitCancelled");
        assert_eq!(cancelled.0, crate::agent::bot::PermitCancelKind::CurrentTurn);
        assert!(actor.pending_cmds.is_empty());

        let mut actor_shut = make_actor();
        actor_shut.pending_cmds.push_back(Cmd::Stop);
        actor_shut.pending_cmds.push_back(Cmd::Shutdown);
        let err_shut = actor_shut.acquire_turn_permit().await.expect_err("pending Shutdown wins");
        let shut = err_shut.downcast_ref::<crate::agent::bot::PermitWaitCancelled>().expect("PermitWaitCancelled");
        assert_eq!(shut.0, crate::agent::bot::PermitCancelKind::Shutdown);
        assert!(actor_shut.shutting_down);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bot_reply_cancelled_or_shutdown_while_waiting_for_permit_keeps_relaying_marker() {
        let dir = std::env::temp_dir().join(format!("codync-botreply-permit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).expect("open store");
        let hub = crate::hub::Hub::new(
            store,
            "botreply-permit-test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).expect("identity"),
            "test".into(),
            0,
        );
        let cfg = bot("b-rep", "ReplyBot", dir.to_str().unwrap());
        hub.store.save_bot(&cfg).expect("save bot");
        hub.spawn_bot(cfg.clone());

        let lane = Lane::main(&cfg.id);
        let insert_relaying = |turn: i64, del_id: &str| {
            let notice = hub
                .store
                .insert_entry(
                    &lane,
                    crate::store::EntryKind::Agent,
                    turn,
                    &json!({
                        "delegationId": del_id,
                        "status": "completed",
                        "relaying": true,
                        "request": {
                            "id": del_id,
                            "from": cfg.id,
                            "to": "b-worker",
                            "status": "completed",
                            "hops": 0,
                            "relaying": true,
                        },
                        "botMessage": {
                            "sourceBotId": cfg.id,
                            "targetBotId": "b-worker",
                            "text": "check",
                            "reply": "done",
                        },
                    }),
                )
                .expect("insert relaying notice");
            hub.store.kv_set(&format!("reply.relaying.{}", notice.id), "full reply").expect("kv relaying");
            notice.id
        };

        let cap = hub.concurrency.status().auto_budget;
        let mut held = Vec::new();
        for _ in 0..cap {
            held.push(
                hub.concurrency
                    .acquire(
                        crate::concurrency::Priority::P0Foreground,
                        crate::concurrency::WorkIsolation::ReadOnlyOrChat,
                    )
                    .await,
            );
        }

        // 1. Cmd::Stop while awaiting permit (n1) and another Cmd::BotReply buffered in pending_cmds (n2).
        let n1 = insert_relaying(1, "del-1");
        let n2 = insert_relaying(2, "del-2");
        hub.send_cmd(
            &cfg.id,
            Cmd::BotReply(crate::chat::team::BotReply::test_reply(Access::Allow).with_entry(n1.clone())),
        )
        .expect("send n1");
        tokio::time::timeout(Duration::from_secs(2), async {
            while hub.concurrency.status().waiting_count < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("n1 enters permit wait");

        hub.send_cmd(
            &cfg.id,
            Cmd::BotReply(crate::chat::team::BotReply::test_reply(Access::Allow).with_entry(n2.clone())),
        )
        .expect("send n2");
        hub.send_cmd(&cfg.id, Cmd::Stop).expect("send stop");
        tokio::time::timeout(Duration::from_secs(1), async {
            while hub.concurrency.status().waiting_count > 0 || hub.runtime(&cfg.id).status != BotStatus::Idle {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Stop clears wait");

        for id in [&n1, &n2] {
            let entry = hub.store.entry(id).expect("entry present");
            assert_eq!(entry.data["relaying"], json!(true), "{id} must retain relaying flag");
            assert!(hub.store.kv_get(&format!("reply.relaying.{id}")).is_some(), "{id} kv payload kept");
        }
        let unrelayed: Vec<String> =
            hub.store.unrelayed_replies().expect("unrelayed").into_iter().map(|e| e.id).collect();
        assert!(unrelayed.contains(&n1) && unrelayed.contains(&n2));

        // 2. Hub::shutdown while awaiting permit (n3) and another buffered in pending_cmds (n4).
        let n3 = insert_relaying(3, "del-3");
        let n4 = insert_relaying(4, "del-4");
        hub.send_cmd(
            &cfg.id,
            Cmd::BotReply(crate::chat::team::BotReply::test_reply(Access::Allow).with_entry(n3.clone())),
        )
        .expect("send n3");
        tokio::time::timeout(Duration::from_secs(2), async {
            while hub.concurrency.status().waiting_count < 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("n3 enters permit wait");
        hub.send_cmd(
            &cfg.id,
            Cmd::BotReply(crate::chat::team::BotReply::test_reply(Access::Allow).with_entry(n4.clone())),
        )
        .expect("send n4");

        tokio::time::timeout(Duration::from_secs(1), hub.shutdown()).await.expect("shutdown completes cleanly");
        assert_eq!(hub.concurrency.status().waiting_count, 0);
        for id in [&n3, &n4] {
            let entry = hub.store.entry(id).expect("entry present");
            assert_eq!(entry.data["relaying"], json!(true), "{id} must retain relaying flag on shutdown");
            assert!(hub.store.kv_get(&format!("reply.relaying.{id}")).is_some(), "{id} kv kept on shutdown");
        }
        let unrelayed_after: Vec<String> =
            hub.store.unrelayed_replies().expect("unrelayed").into_iter().map(|e| e.id).collect();
        assert!(unrelayed_after.contains(&n3) && unrelayed_after.contains(&n4));

        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconfigure_primary_model_while_on_fallback_switches_to_step_zero_and_clears_fallback_kv() {
        let dir = std::env::temp_dir().join(format!("codync-bug17a-reconfig-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::open(&dir.join("codync.db")).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = crate::hub::Hub::new(store, "test-host".into(), identity, "tok".into(), 0);

        let initial: crate::store::BotConfig = serde_json::from_value(json!({
            "id": "b-reconf",
            "name": "Designer",
            "backend": "antigravity",
            "model": "gemini-pro-orchestrator-neon",
            "modelOptions": {"thought_level": "xhigh"},
            "fallbacks": [
                {"backend": "codex", "model": "gpt-5.4", "modelOptions": {"reasoning_effort": "high"}}
            ]
        }))
        .unwrap();
        hub.store.save_bot(&initial).unwrap();

        let mut actor = super::super::fallback::tests::actor_with(initial.clone(), hub.clone());
        actor.switch_to(1).await;
        assert_eq!(actor.cfg.backend, "codex");
        assert!(hub.store.kv_get("fallback.on.b-reconf").is_some(), "fallback key persisted while on step 1");

        // User edits primary Step 0 model/options while actor is resting on fallback step 1.
        let mut updated = initial.clone();
        updated.backend = "antigravity".into();
        updated.model = Some("claude-opus-5-5".into());
        updated.model_options.clear();
        hub.store.save_bot(&updated).unwrap();

        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        assert!(actor.on_cmd(Cmd::Reconfigure(Box::new(updated)), &done_tx).await);

        assert_eq!(actor.cfg.backend, "antigravity");
        assert_eq!(actor.cfg.model.as_deref(), Some("claude-opus-5-5"));
        assert!(actor.cfg.model_options.is_empty(), "stale fallback model_options must not leak");
        assert_eq!(hub.store.kv_get("fallback.on.b-reconf"), None, "stale fallback.on key must be deleted");
        assert!(hub.runtime("b-reconf").agent_step.is_none(), "runtime agent_step cleared back to step 0");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reconfigure_primary_model_while_on_fallback_posts_back_notice_not_manual_handoff() {
        let dir = std::env::temp_dir().join(format!("codync-reconfig-back-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::open(&dir.join("codync.db")).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = crate::hub::Hub::new(store, "test-host".into(), identity, "tok".into(), 0);

        let initial: crate::store::BotConfig = serde_json::from_value(json!({
            "id": "b-reconf-back",
            "name": "Relay",
            "backend": "custom",
            "command": "true",
            "fallbacks": [{"backend": "codex", "command": "true"}]
        }))
        .unwrap();
        hub.store.save_bot(&initial).unwrap();

        let mut actor = super::super::fallback::tests::actor_with(initial.clone(), hub.clone());
        actor.switch_to(1).await;
        actor.set_session(None, Some("standin-s1"));

        let mut updated = initial.clone();
        updated.model = Some("bigger".into());
        hub.store.save_bot(&updated).unwrap();

        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        assert!(actor.on_cmd(Cmd::Reconfigure(Box::new(updated)), &done_tx).await);

        let entries = hub.store.history("b-reconf-back", i64::MAX, 20).unwrap();
        assert!(
            entries
                .iter()
                .any(|e| e.data["agentSwitch"]["back"] == true && e.data["text"] == "Back on Custom command."),
            "expected Back on notice, got: {entries:?}"
        );
        assert!(
            !entries.iter().any(|e| e.data["agentSwitch"]["manual"] == true),
            "must not emit manual Context handoff pending notice: {entries:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_reply_item(id: &str, text: &str) -> Queued {
        Queued::BotReply(
            crate::chat::team::BotReply::test_reply(Access::Allow)
                .with_request_id(id)
                .with_outcome(Ok(text.to_owned())),
        )
    }

    fn test_report_item(task_id: &str) -> Queued {
        Queued::TaskReport(work::Report {
            task: task_id.to_owned(),
            title: format!("Title {task_id}"),
            outcome: Ok("done".to_owned()),
            round: 0,
            hops: 0,
            level: None,
            worktree: None,
            told: Vec::new(),
        })
    }

    fn test_user_item(lane: &Lane, id: &str, text: &str) -> Queued {
        Queued::User { lane: lane.clone(), entry_id: id.to_owned(), text: text.to_owned() }
    }

    fn queued_tag(item: &Queued) -> String {
        match item {
            Queued::User { entry_id, .. } => format!("user:{entry_id}"),
            Queued::BotReply(r) => format!("reply:{}", r.request_id()),
            Queued::TaskReport(r) => format!("report:{}", r.task),
            Queued::FollowUp(id) => format!("followup:{id}"),
            Queued::Compact { idle } => format!("compact:{idle}"),
            _ => "other".to_owned(),
        }
    }

    #[test]
    fn priority_dequeue_puts_user_ahead_of_bot_reply_and_background_turns() {
        let main = Lane::main("b-prio");
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(test_reply_item("r1", "reply payload 1"));
        queue.push_back(test_report_item("t1"));
        queue.push_back(Queued::FollowUp("f1".to_owned()));
        queue.push_back(test_user_item(&main, "u1", "user first"));

        let (lane, batch) = pop_priority_user_batch(&mut queue).expect("user batch extracted ahead of bot reply");
        assert_eq!(lane, main);
        assert_eq!(batch, vec![("u1".to_owned(), "user first".to_owned())]);

        let remaining: Vec<String> = queue.iter().map(queued_tag).collect();
        assert_eq!(remaining, vec!["reply:r1", "report:t1", "followup:f1"]);
        match queue.front() {
            Some(Queued::BotReply(reply)) => {
                assert_eq!(reply.request_id(), "r1");
                assert_eq!(reply.outcome(), Ok("reply payload 1"));
            }
            _ => panic!("expected intact BotReply r1 at front after user extraction"),
        }
        assert!(pop_priority_user_batch(&mut queue).is_none());
    }

    #[test]
    fn priority_dequeue_batches_interleaved_user_messages_and_preserves_fifo_order() {
        let main = Lane::main("b-interleave");
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(test_reply_item("r1", "reply 1"));
        queue.push_back(test_user_item(&main, "u1", "user 1"));
        queue.push_back(test_reply_item("r2", "reply 2"));
        queue.push_back(test_user_item(&main, "u2", "user 2"));
        queue.push_back(test_report_item("t1"));
        queue.push_back(test_user_item(&main, "u3", "user 3"));
        queue.push_back(test_reply_item("r3", "reply 3"));

        let (lane, batch) = pop_priority_user_batch(&mut queue).expect("all same-lane user messages batched");
        assert_eq!(lane, main);
        assert_eq!(
            batch,
            vec![
                ("u1".to_owned(), "user 1".to_owned()),
                ("u2".to_owned(), "user 2".to_owned()),
                ("u3".to_owned(), "user 3".to_owned()),
            ]
        );
        let remaining: Vec<String> = queue.iter().map(queued_tag).collect();
        assert_eq!(remaining, vec!["reply:r1", "reply:r2", "report:t1", "reply:r3"]);
        assert!(pop_priority_user_batch(&mut queue).is_none());

        // Cross-lane boundary keeps strict FIFO order across user lanes while still preempting BotReply.
        let l1 = Lane::main("l1");
        let l2 = Lane::main("l2");
        let mut multi_lane = std::collections::VecDeque::from([
            test_reply_item("r1", "reply 1"),
            test_user_item(&l1, "u1", "l1 first"),
            test_user_item(&l2, "u2", "l2 second"),
            test_user_item(&l1, "u3", "l1 third"),
        ]);
        let (first_lane, first_batch) = pop_priority_user_batch(&mut multi_lane).expect("l1 first");
        assert_eq!(first_lane, l1);
        assert_eq!(first_batch, vec![("u1".to_owned(), "l1 first".to_owned())]);
        let (second_lane, second_batch) = pop_priority_user_batch(&mut multi_lane).expect("l2 second");
        assert_eq!(second_lane, l2);
        assert_eq!(second_batch, vec![("u2".to_owned(), "l2 second".to_owned())]);
        let (third_lane, third_batch) = pop_priority_user_batch(&mut multi_lane).expect("l1 third");
        assert_eq!(third_lane, l1);
        assert_eq!(third_batch, vec![("u3".to_owned(), "l1 third".to_owned())]);
        assert_eq!(multi_lane.iter().map(queued_tag).collect::<Vec<_>>(), vec!["reply:r1"]);
    }

    #[test]
    fn priority_dequeue_returns_none_without_user_messages_and_respects_leading_compact() {
        let mut bg_only = std::collections::VecDeque::from([
            test_reply_item("r1", "reply 1"),
            test_report_item("t1"),
            test_reply_item("r2", "reply 2"),
        ]);
        assert!(pop_priority_user_batch(&mut bg_only).is_none());
        assert_eq!(bg_only.iter().map(queued_tag).collect::<Vec<_>>(), vec!["reply:r1", "report:t1", "reply:r2"]);

        let main = Lane::main("b-compact");
        let mut compact_first = std::collections::VecDeque::from([
            Queued::Compact { idle: false },
            test_reply_item("r1", "reply 1"),
            test_user_item(&main, "u1", "user 1"),
        ]);
        assert!(pop_priority_user_batch(&mut compact_first).is_none(), "leading Compact keeps its front slot");
        let _ = compact_first.pop_front();
        let (_, batch) = pop_priority_user_batch(&mut compact_first).expect("user extracted once Compact runs");
        assert_eq!(batch, vec![("u1".to_owned(), "user 1".to_owned())]);
        assert_eq!(compact_first.iter().map(queued_tag).collect::<Vec<_>>(), vec!["reply:r1"]);
    }

    #[test]
    fn priority_dequeue_respects_non_front_compact_barrier() {
        let main = Lane::main("b-compact-barrier");

        // Case 1: [BotReply, Compact, User] -> User cannot leapfrog Compact barrier.
        let mut behind_compact = std::collections::VecDeque::from([
            test_reply_item("r1", "reply 1"),
            Queued::Compact { idle: false },
            test_user_item(&main, "u1", "user behind compact"),
        ]);
        assert!(
            pop_priority_user_batch(&mut behind_compact).is_none(),
            "user behind non-front Compact must not bypass Compact"
        );
        assert_eq!(
            behind_compact.iter().map(queued_tag).collect::<Vec<_>>(),
            vec!["reply:r1", "compact:false", "user:u1"]
        );
        // Drain BotReply and Compact in FIFO order; then User drains cleanly.
        let _ = behind_compact.pop_front();
        assert!(pop_priority_user_batch(&mut behind_compact).is_none());
        let _ = behind_compact.pop_front();
        let (_, batch) = pop_priority_user_batch(&mut behind_compact).expect("user drains after Compact");
        assert_eq!(batch, vec![("u1".to_owned(), "user behind compact".to_owned())]);

        // Case 2: [BotReply, User(u1), Compact, User(u2)] -> only u1 (ahead of Compact) is batched.
        let mut split_by_compact = std::collections::VecDeque::from([
            test_reply_item("r1", "reply 1"),
            test_user_item(&main, "u1", "before compact"),
            Queued::Compact { idle: false },
            test_user_item(&main, "u2", "after compact"),
        ]);
        let (_, batch) = pop_priority_user_batch(&mut split_by_compact).expect("u1 ahead of Compact extracted");
        assert_eq!(batch, vec![("u1".to_owned(), "before compact".to_owned())]);
        assert_eq!(
            split_by_compact.iter().map(queued_tag).collect::<Vec<_>>(),
            vec!["reply:r1", "compact:false", "user:u2"]
        );
    }
}

#[cfg(all(test, unix))]
mod turbo_tests {
    use super::*;
    use crate::agent::bot::test_support::{
        SID, TurboFixture, turbo_cfg, turbo_test_actor, turbo_test_actor_with_prompt_error,
    };
    use crate::chat::calls::context::tests::hub;
    use crate::chat::group::{Asked, GroupTurn, TurnKind};
    use crate::chat::team::control::Level;
    use codync_agent::modes::BYPASS as TURBO;
    use codync_network::Access;
    use serde_json::{Value, json};
    use std::time::Duration;

    const PROCESS_EXIT: Duration = Duration::from_secs(20);

    fn fixture_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("codync-turbo-regression-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create the fixture folder");
        dir
    }

    fn calls(log: &std::path::Path) -> Vec<Value> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("one ACP call"))
            .collect()
    }

    async fn wait_for_prompts(log: &std::path::Path, count: usize, label: &str) -> Vec<Value> {
        tokio::time::timeout(PROCESS_EXIT, async {
            loop {
                let calls = calls(log);
                if calls.iter().filter(|c| c["method"] == "session/prompt").count() >= count {
                    return calls;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{label}: no prompt reached an ACP process"))
    }

    async fn wait_for_exit(pid: u32) {
        tokio::time::timeout(PROCESS_EXIT, async {
            loop {
                // SAFETY: signal 0 only checks whether the old fixture process still exists.
                if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the old Turbo process {pid} stayed alive"));
    }

    fn assert_restricted(log: &[Value], label: &str) {
        let prompts: Vec<_> = log.iter().filter(|c| c["method"] == "session/prompt").collect();
        assert!(!prompts.is_empty(), "{label}: no prompt reached a process: {log:?}");
        assert!(
            prompts.iter().all(|c| c["turbo"] == false),
            "{label}: a prompt reached an unrestricted process: {log:?}"
        );
        assert!(
            log.iter()
                .any(|c| c["method"] == "session/resume" && c["turbo"] == false && c["params"]["sessionId"] == SID),
            "{label}: the session id wasn't kept: {log:?}"
        );
    }

    fn pid(fixture: &TurboFixture) -> u32 {
        fixture.actor.conn.as_ref().and_then(|c| c.acp.pid()).expect("the fixture process has a pid")
    }

    fn reply(access: Access) -> crate::chat::team::BotReply {
        crate::chat::team::BotReply::with_access(access)
    }

    fn group_turn(fixture: &TurboFixture, access: Access) -> GroupTurn {
        let group = format!("{}-room", fixture.actor.cfg.id);
        let mut group_cfg = crate::chat::calls::context::tests::bot(&group, "Room", &fixture.actor.cfg.cwd);
        group_cfg.kind = crate::store::BotKind::Group;
        group_cfg.members = vec![fixture.actor.cfg.id.clone()];
        fixture.actor.hub.store.save_bot(&group_cfg).expect("save group");
        fixture.actor.hub.store.save_bot(&fixture.actor.cfg).expect("save group member");
        let lane = Lane::main(&group);
        let epoch = fixture.actor.hub.groups.start_test_epoch(&lane);
        let (tx, _rx) = tokio::sync::oneshot::channel();
        GroupTurn {
            lane,
            asked: Asked {
                kind: TurnKind::Request,
                access,
                fallback: None,
                request: None,
                delivers: None,
                lead: None,
                hops: 0,
            },
            prompt: "a restricted room request".into(),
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
        }
    }

    fn external_thread(owner: &mut TurboFixture, id: &str, level: Level) -> Lane {
        let task = json!({
            "id": "task-restricted", "title": "Restricted thread", "brief": "a restricted thread turn",
            "source": {"kind": "user"}, "status": "working", "order": 0, "createdAt": 0, "startedAt": 1,
            "thread": id, "startedBy": {"client": "external", "label": "App", "level": level},
        });
        let key = format!("work.{}", owner.actor.cfg.id);
        let mut tasks: Vec<Value> =
            owner.actor.hub.store.kv_get(&key).and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
        tasks.push(task);
        owner.actor.hub.store.kv_set(&key, &Value::Array(tasks).to_string()).expect("save task");
        let mut thread_cfg =
            turbo_cfg(id, std::path::Path::new(&owner.actor.cfg.cwd), Some(&owner.actor.cfg.id), false);
        thread_cfg.cwd.clone_from(&owner.actor.cfg.cwd);
        owner.actor.hub.store.save_bot(&thread_cfg).expect("save thread bot");
        owner.actor.cfg = thread_cfg;
        owner.actor.base = owner.actor.cfg.clone();
        owner.actor.lane = Lane::main(id);
        owner.actor.lane.clone()
    }

    async fn assert_request_boundary(access: Access) {
        crate::agent::init_runtime();
        let dir = fixture_dir("request");
        let cfg = turbo_cfg("turbo-request", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let old = pid(&fixture);
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture.actor.hub.ceilings.set(&fixture.actor.cfg.id, access);
        fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "a restricted request", false, &done_tx)
            .await
            .expect("restricted turn starts");
        wait_for_exit(old).await;
        let log = wait_for_prompts(&fixture.log, 1, "restricted request").await;
        assert_restricted(&log, "a restricted request");
    }

    #[tokio::test]
    async fn a_request_held_to_ask_retires_turbo_before_its_prompt() {
        assert_request_boundary(Access::Ask).await;
    }

    #[tokio::test]
    async fn a_request_held_to_auto_retires_turbo_before_its_prompt() {
        assert_request_boundary(Access::Auto).await;
    }

    async fn assert_reply_boundary(access: Access) {
        crate::agent::init_runtime();
        let dir = fixture_dir("reply");
        let cfg = turbo_cfg("turbo-reply", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let old = pid(&fixture);
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture.actor.queue.push_back(Queued::BotReply(reply(access)));
        fixture.actor.next_in_queue(&done_tx).await;
        wait_for_exit(old).await;
        let log = wait_for_prompts(&fixture.log, 1, "restricted reply").await;
        assert_restricted(&log, "a restricted bot reply");
    }

    #[tokio::test]
    async fn a_reply_held_to_ask_retires_turbo_before_its_prompt() {
        Box::pin(assert_reply_boundary(Access::Ask)).await;
    }

    #[tokio::test]
    async fn a_reply_held_to_auto_retires_turbo_before_its_prompt() {
        Box::pin(assert_reply_boundary(Access::Auto)).await;
    }

    async fn assert_group_boundary(access: Access) {
        crate::agent::init_runtime();
        let dir = fixture_dir("group");
        let cfg = turbo_cfg("turbo-group", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let old = pid(&fixture);
        let turn = group_turn(&fixture, access);
        fixture.actor.queue.push_back(Queued::Group(turn));
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture.actor.next_in_queue(&done_tx).await;
        wait_for_exit(old).await;
        let log = wait_for_prompts(&fixture.log, 1, "restricted group").await;
        assert_restricted(&log, "a restricted group request");
    }

    #[tokio::test]
    async fn a_group_request_held_to_ask_retires_turbo_before_its_prompt() {
        Box::pin(assert_group_boundary(Access::Ask)).await;
    }

    #[tokio::test]
    async fn a_group_request_held_to_auto_retires_turbo_before_its_prompt() {
        Box::pin(assert_group_boundary(Access::Auto)).await;
    }

    async fn assert_thread_boundary(level: Level) {
        crate::agent::init_runtime();
        let dir = fixture_dir("thread");
        let owner = turbo_cfg("turbo-owner", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), owner, &dir, Access::Allow, Some(true)).await;
        let thread = external_thread(&mut fixture, "turbo-thread", level);
        let old = pid(&fixture);
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture
            .actor
            .start_turn(thread, &[], "a restricted thread turn", false, &done_tx)
            .await
            .expect("thread turn starts");
        wait_for_exit(old).await;
        let log = wait_for_prompts(&fixture.log, 1, "restricted thread").await;
        assert_restricted(&log, "a restricted thread turn");
    }

    #[tokio::test]
    async fn a_thread_held_to_ask_retires_turbo_before_its_prompt() {
        assert_thread_boundary(Level::Ask).await;
    }

    #[tokio::test]
    async fn a_thread_held_to_auto_retires_turbo_before_its_prompt() {
        assert_thread_boundary(Level::Auto).await;
    }

    #[tokio::test]
    async fn a_plan_thread_never_runs_on_the_owners_turbo_process_nor_outside_the_sandbox() {
        crate::agent::init_runtime();
        let dir = fixture_dir("plan");
        let cfg = turbo_cfg("turbo-plan-thread", &dir, None, true);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let old = pid(&fixture);
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        // Unit tests never sandbox: the plan turn is refused, and the process that started outside it stops.
        let refused = fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "a plan turn", false, &done_tx)
            .await
            .expect_err("a plan turn outside the sandbox is refused");
        assert!(format!("{refused:#}").contains("Plan mode isn't available"), "{refused:#}");
        wait_for_exit(old).await;
        let prompted = std::fs::read_to_string(&fixture.log).unwrap_or_default();
        assert!(!prompted.contains("a plan turn"), "no prompt reached the agent");
    }

    #[tokio::test]
    async fn a_custom_command_carrying_the_flag_keeps_its_process_across_turns() {
        crate::agent::init_runtime();
        let dir = fixture_dir("custom-flag");
        let mut cfg = turbo_cfg("custom-flag", &dir, None, false);
        cfg.mode = Some("default".into());
        cfg.command = Some(format!(
            "python3 -X utf8 -u '{}' {}",
            dir.join("turbo_acp.py").display(),
            codync_agent::turbo::SKIP_PERMISSIONS
        ));
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, None).await;
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "a turn on the user's own command", false, &done_tx)
            .await
            .expect("the turn starts");
        assert!(!fixture.actor.conn.as_ref().expect("a process").turbo, "the user's own flag isn't Turbo's");
        let old = pid(&fixture);

        fixture.actor.enforce_turn_turbo_boundary().await;

        assert_eq!(pid(&fixture), old, "the user's own command isn't restarted before every turn");
    }

    #[tokio::test]
    async fn crossing_turbo_mid_turn_leaves_the_running_turn_its_process() {
        crate::agent::init_runtime();
        let dir = fixture_dir("mid-turn");
        let cfg = turbo_cfg("turbo-mid-turn", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "a turbo turn", false, &done_tx)
            .await
            .expect("turbo turn starts");
        assert!(fixture.actor.turn.is_some(), "the turn is running");
        let old = pid(&fixture);

        let mut native = fixture.actor.cfg.clone();
        native.mode = Some("default".into());
        fixture.actor.on_cmd(Cmd::Reconfigure(Box::new(native)), &done_tx).await;

        assert_eq!(pid(&fixture), old, "the running turn keeps its process until it ends");
        assert!(fixture.actor.restart_before_turn, "the next turn starts without Turbo's flag");
    }

    #[tokio::test]
    async fn a_custom_command_never_restarts_a_restricted_process_for_turbo() {
        crate::agent::init_runtime();
        let dir = fixture_dir("custom-command");
        let mut cfg = turbo_cfg("turbo-custom", &dir, None, false);
        cfg.command = Some("my-agy".into());
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(false)).await;
        let old = pid(&fixture);

        fixture.actor.enforce_turn_turbo_boundary().await;

        assert_eq!(pid(&fixture), old, "a user command doesn't carry Turbo's flag");
        assert!(!fixture.actor.restart_before_turn, "no restart is owed across a flag that can't be used");
    }

    fn test_profile_slot(profile_id: &str) -> std::path::PathBuf {
        let slot = crate::service::data_dir().join("login-profiles/antigravity").join(profile_id);
        std::fs::create_dir_all(slot.join("antigravity-acp")).expect("profile slot");
        std::fs::write(slot.join("antigravity-acp/antigravity-oauth-token"), "tok").expect("cli token");
        slot
    }

    #[tokio::test]
    async fn another_bot_on_the_same_profile_does_not_take_turbo_away() {
        crate::agent::init_runtime();
        let dir = fixture_dir("shared-profile");
        let cfg = turbo_cfg("turbo-shared", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let old = pid(&fixture);

        // Both bots run on the same synthetic profile. The slot has agy's token, so the official CLI can serve it;
        // `allow_turbo` is the catalog gate the other bot's chat consults when it enables the same profile.
        let profile = crate::agent::login_profiles::add(
            &fixture.actor.hub.store,
            "antigravity",
            crate::agent::login_profiles::Kind::Account,
        )
        .await
        .expect("add profile");
        let profile_id = profile["id"].as_str().expect("profile id").to_owned();
        let slot = test_profile_slot(&profile_id);
        fixture.actor.cfg.login_profile = Some(profile_id.clone());
        let other_cfg = turbo_cfg("other-shared", &dir, None, false);
        let other_id = other_cfg.id.clone();
        fixture.actor.hub.store.save_bot(&other_cfg).expect("save other bot");
        assert!(crate::api::host::allow_turbo(&fixture.actor.hub, "antigravity", Some(&profile_id), Some(&other_id)));

        // The other bot's concurrent launch falls back to the registry build for a process-local failure. That
        // observation is shared per profile, but must not revoke this bot's Turbo permission: agy can still serve it.
        codync_agent::backends::antigravity::note_launch(
            Some(&profile_id),
            Some(&codync_agent::backends::LaunchReport {
                server: Some(codync_agent::backends::Server::Registry),
                fallback: Some(codync_agent::backends::antigravity::Fallback::LaunchFailed),
            }),
        );
        assert!(crate::api::host::allow_turbo(&fixture.actor.hub, "antigravity", Some(&profile_id), Some(&other_id)));
        assert!(
            super::super::modes::antigravity_cli_usable(&fixture.actor.hub.store, Some(&profile_id)),
            "a concurrent registry fallback on a CLI-signed-in profile must not suppress Turbo"
        );

        fixture.actor.enforce_turn_turbo_boundary().await;

        assert_eq!(pid(&fixture), old, "the Turbo process was retired by another bot's launch");
        assert!(fixture.actor.conn.as_ref().is_some_and(|c| c.turbo), "the Turbo process is no longer available");
        assert!(!fixture.actor.restart_before_turn, "the next turn would not start a Turbo process");
        let _ = std::fs::remove_dir_all(&slot);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_registry_only_profile_still_blocks_turbo_after_a_concurrent_launch() {
        crate::agent::init_runtime();
        let hub = hub();
        let profile =
            crate::agent::login_profiles::add(&hub.store, "antigravity", crate::agent::login_profiles::Kind::Account)
                .await
                .expect("add profile");
        let profile_id = profile["id"].as_str().expect("profile id").to_owned();
        let slot = crate::service::data_dir().join("login-profiles/antigravity").join(&profile_id);
        std::fs::create_dir_all(slot.join("antigravity-acp")).expect("profile slot");
        std::fs::write(slot.join("antigravity-acp/acp_token.json"), "{}").expect("registry token");

        codync_agent::backends::antigravity::note_launch(
            Some(&profile_id),
            Some(&codync_agent::backends::LaunchReport {
                server: Some(codync_agent::backends::Server::Registry),
                fallback: Some(codync_agent::backends::antigravity::Fallback::LaunchFailed),
            }),
        );
        assert!(!super::super::modes::antigravity_cli_usable(&hub.store, Some(&profile_id)));
        let _ = std::fs::remove_dir_all(&slot);
    }

    #[tokio::test]
    async fn a_local_turbo_turn_replaces_a_restricted_process_and_keeps_the_session() {
        crate::agent::init_runtime();
        let dir = fixture_dir("restore");
        let cfg = turbo_cfg("turbo-restore", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(false)).await;
        let old = pid(&fixture);

        fixture.actor.enforce_turn_turbo_boundary().await;

        wait_for_exit(old).await;
        assert!(fixture.actor.conn.is_none(), "the restricted process was retired");
        assert!(fixture.actor.restart_before_turn, "the next turn starts the Turbo process");
        fixture.release_search_path();
        let next = turbo_test_actor(hub(), fixture.actor.cfg.clone(), &dir, Access::Allow, Some(true)).await;
        let log = calls(&fixture.log);
        assert!(log.iter().any(|c| c["turbo"] == true), "a local turn must be able to use Turbo again");
        drop(next);
    }

    #[tokio::test]
    async fn native_mode_changes_keep_the_same_process() {
        crate::agent::init_runtime();
        let dir = fixture_dir("native-modes");
        let mut cfg = turbo_cfg("native-modes", &dir, None, false);
        cfg.mode = Some("default".into());
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(false)).await;
        let old = pid(&fixture);
        let (done_tx, _done_rx) = mpsc::unbounded_channel();

        for mode in ["auto", "accept-edits", "default"] {
            let mut changed = fixture.actor.cfg.clone();
            changed.mode = Some(mode.to_owned());
            fixture.actor.on_cmd(Cmd::Reconfigure(Box::new(changed.clone())), &done_tx).await;
            assert_eq!(pid(&fixture), old, "switching among native modes {mode} must not restart the process");
            let mut before = changed.clone();
            before.mode = Some("default".into());
            assert!(!crate::agent::bot::modes::crosses_turbo(&before, &changed));
        }
    }

    #[tokio::test]
    async fn crossing_into_and_out_of_turbo_retires_the_process_and_preserves_the_session() {
        crate::agent::init_runtime();
        let dir = fixture_dir("crossings");
        let mut cfg = turbo_cfg("turbo-crossings", &dir, None, false);
        cfg.mode = Some("default".into());
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(false)).await;
        let old = pid(&fixture);
        let (done_tx, _done_rx) = mpsc::unbounded_channel();

        let mut turbo = fixture.actor.cfg.clone();
        turbo.mode = Some(TURBO.into());
        fixture.actor.on_cmd(Cmd::Reconfigure(Box::new(turbo)), &done_tx).await;
        wait_for_exit(old).await;
        assert!(fixture.actor.conn.is_none(), "the old process was retired before the Turbo turn");
        assert!(fixture.actor.restart_before_turn, "a new process carries Turbo's flag");
        assert_eq!(fixture.actor.session_id.as_deref(), Some(SID), "the session survives a Turbo crossing");
        assert!(!fixture.actor.conn.as_ref().is_some_and(|c| c.turbo), "no stale Turbo process is held");

        let mut native = fixture.actor.cfg.clone();
        native.mode = Some("default".into());
        fixture.actor.on_cmd(Cmd::Reconfigure(Box::new(native)), &done_tx).await;
        assert!(fixture.actor.conn.is_none(), "the old Turbo process was retired before the native turn");
        assert_eq!(fixture.actor.session_id.as_deref(), Some(SID), "the session survives the way back");
    }

    #[tokio::test]
    async fn no_stale_turbo_process_survives_a_restricted_turn() {
        crate::agent::init_runtime();
        let dir = fixture_dir("no-stale");
        let cfg = turbo_cfg("turbo-no-stale", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let old = pid(&fixture);
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture.actor.hub.ceilings.set(&fixture.actor.cfg.id, Access::Ask);
        fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "a restricted turn", false, &done_tx)
            .await
            .expect("restricted turn starts");
        wait_for_exit(old).await;
        let log = wait_for_prompts(&fixture.log, 1, "restricted turn").await;
        let restricted_pids: std::collections::HashSet<_> =
            log.iter().filter(|c| c["method"] == "session/prompt").filter_map(|c| c["pid"].as_u64()).collect();
        assert!(!restricted_pids.contains(&u64::from(old)), "the old Turbo process still took a prompt");
        assert!(fixture.actor.conn.as_ref().is_none_or(|c| !c.turbo), "a stale Turbo process is still held");
    }

    fn drain_turn_finished(hub: &crate::hub::Hub) -> Vec<Value> {
        hub.analytics.take_events().into_iter().filter(|event| event["event"] == "turn_finished").collect()
    }

    #[tokio::test]
    async fn a_crashed_turbo_turn_still_reports_turbo_active() {
        crate::agent::init_runtime();
        let dir = fixture_dir("crashed-turbo-analytics");
        let cfg = turbo_cfg("turbo-crash", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "a turbo turn that crashes", false, &done_tx)
            .await
            .expect("turbo turn starts");
        assert!(fixture.actor.turn_turbo);

        fixture.actor.on_incoming(Some(codync_agent::acp::Incoming::Closed { stderr_tail: "boom".into() })).await;
        assert!(fixture.actor.conn.is_none(), "crash clears conn");

        fixture.actor.report_turn(false, Some(&anyhow!("process exited")), "error");
        let events = drain_turn_finished(&fixture.actor.hub);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["properties"]["outcome"], "failed");
        assert_eq!(events[0]["properties"]["turbo"], true);
        assert_eq!(events[0]["properties"]["turbo_requested"], true);
    }

    #[tokio::test]
    async fn a_force_stopped_turbo_turn_still_reports_turbo_active() {
        crate::agent::init_runtime();
        let dir = fixture_dir("stopped-turbo-analytics");
        let cfg = turbo_cfg("turbo-stop", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "a turbo turn force-stopped", false, &done_tx)
            .await
            .expect("turbo turn starts");
        assert!(fixture.actor.turn_turbo);

        fixture.actor.kill_agent().await;
        assert!(fixture.actor.conn.is_none(), "forced stop takes conn");

        fixture.actor.report_turn(true, None, "cancelled");
        let events = drain_turn_finished(&fixture.actor.hub);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["properties"]["outcome"], "stopped");
        assert_eq!(events[0]["properties"]["turbo"], true);
        assert_eq!(events[0]["properties"]["turbo_requested"], true);
    }

    #[tokio::test]
    async fn a_restricted_turn_reports_turbo_requested_false() {
        crate::agent::init_runtime();
        let dir = fixture_dir("restricted-turbo-analytics");
        let cfg = turbo_cfg("turbo-restricted-analytics", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(true)).await;
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture.actor.hub.ceilings.set(&fixture.actor.cfg.id, Access::Ask);
        fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "a restricted turn", false, &done_tx)
            .await
            .expect("restricted turn starts");
        assert!(!fixture.actor.turn_turbo);

        fixture.actor.report_turn(false, None, "end_turn");
        let events = drain_turn_finished(&fixture.actor.hub);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["properties"]["turbo"], false);
        assert_eq!(events[0]["properties"]["turbo_requested"], true);
        assert_eq!(events[0]["properties"]["ceiling"], "ask");
    }

    #[tokio::test]
    async fn a_session_prompt_written_then_rejected_by_json_rpc_does_not_confirm_its_handoff() {
        crate::agent::init_runtime();
        let dir = std::env::temp_dir().join(format!("codync-turbo-regression-prompt-error-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create the fixture folder");
        let cfg = turbo_cfg("turbo-prompt-error", &dir, None, false);
        let hub = hub();
        let mut fixture = turbo_test_actor_with_prompt_error(hub.clone(), cfg, &dir, Access::Allow, Some(true)).await;
        let (handoff_tx, mut handoff_rx) = mpsc::unbounded_channel();
        fixture.actor.handoff_tx = Some(handoff_tx);
        fixture.actor.session_id = Some("old-session".into());
        fixture.actor.hub.store.save_bot(&fixture.actor.cfg).expect("save bot");
        fixture.actor.hub.store.set_session(&fixture.actor.cfg.id, Some("old-session")).expect("save old session");
        fixture
            .actor
            .hub
            .store
            .insert_entry(
                &Lane::main(&fixture.actor.cfg.id),
                crate::store::EntryKind::User,
                1,
                &json!({"text": "ship the release"}),
            )
            .expect("insert user request");
        let card = crate::chat::handoff::draft(
            &fixture.actor.hub,
            &fixture.actor.cfg,
            "old-session",
            crate::chat::handoff::Reason::Cold,
        )
        .expect("draft handoff");
        crate::chat::handoff::take(&fixture.actor.hub, &fixture.actor.cfg.id).expect("take").expect("Ready");
        fixture.actor.handoff_card = Some(card.id.clone());
        fixture.actor.pending_session = Some(SID.to_owned());
        fixture.actor.handoff = Some("summary".into());

        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture
            .actor
            .start_turn(fixture.actor.lane.clone(), &[], "ship the release", false, &done_tx)
            .await
            .expect("turn starts");
        let log = wait_for_prompts(&fixture.log, 1, "prompt was written to the ACP fixture").await;
        assert!(log.iter().any(|c| c["method"] == "session/prompt"), "the write happened before the error");

        let (token, accepted) = tokio::time::timeout(PROCESS_EXIT, handoff_rx.recv())
            .await
            .expect("the failed response settles the handoff")
            .expect("handoff completion");
        assert_eq!(token.card, card.id);
        assert_eq!(token.session, SID);
        assert!(!accepted, "a JSON-RPC error is not acceptance");
        fixture.actor.settle_accepted_handoff(&token, accepted);

        let entry = fixture.actor.hub.store.entry(&card.id).expect("card kept for verification");
        assert_eq!(entry.data["handoff"]["status"], json!("draft"));
        assert_eq!(entry.data["handoff"]["delivery"], json!("needs_verification"));
        assert_eq!(
            fixture.actor.hub.store.bot(&fixture.actor.cfg.id).unwrap().unwrap().session_id.as_deref(),
            Some("old-session")
        );
        assert_eq!(fixture.actor.session_id.as_deref(), Some("old-session"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn actor_next_in_queue_prioritizes_user_messages_ahead_of_bot_replies_without_loss() {
        crate::agent::init_runtime();
        let dir = fixture_dir("prio-actor");
        let cfg = turbo_cfg("prio-actor", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(false)).await;
        fixture.actor.hub.store.save_bot(&fixture.actor.cfg).expect("save bot");

        let lane = Lane::main(&fixture.actor.cfg.id);
        let u1 = fixture
            .actor
            .hub
            .store
            .insert_entry(&lane, crate::store::EntryKind::User, 1, &json!({"text": "user-msg-1", "status": "queued"}))
            .expect("insert u1");
        let u2 = fixture
            .actor
            .hub
            .store
            .insert_entry(&lane, crate::store::EntryKind::User, 2, &json!({"text": "user-msg-2", "status": "queued"}))
            .expect("insert u2");

        fixture.actor.queue.push_back(Queued::BotReply(
            crate::chat::team::BotReply::test_reply(Access::Allow)
                .with_request_id("req-1")
                .with_outcome(Ok("bot-reply-1".into())),
        ));
        fixture.actor.queue.push_back(Queued::User {
            lane: lane.clone(),
            entry_id: u1.id.clone(),
            text: "user-msg-1".into(),
        });
        fixture.actor.queue.push_back(Queued::BotReply(
            crate::chat::team::BotReply::test_reply(Access::Allow)
                .with_request_id("req-2")
                .with_outcome(Ok("bot-reply-2".into())),
        ));
        fixture.actor.queue.push_back(Queued::User {
            lane: lane.clone(),
            entry_id: u2.id.clone(),
            text: "user-msg-2".into(),
        });

        let (done_tx, mut done_rx) = mpsc::unbounded_channel();
        fixture.actor.next_in_queue(&done_tx).await;

        let done1 = tokio::time::timeout(PROCESS_EXIT, done_rx.recv())
            .await
            .expect("first turn finishes")
            .expect("done1 payload");
        let prompts1 = wait_for_prompts(&fixture.log, 1, "user priority turn").await;
        let p1 = prompts1.iter().filter(|c| c["method"] == "session/prompt").collect::<Vec<_>>();
        assert_eq!(p1.len(), 1, "only user batch ran first");
        let p1_text = p1[0]["params"]["prompt"][0]["text"].as_str().expect("p1 text");
        let pos_u1 = p1_text.find("user-msg-1").expect("user-msg-1 present in prompt 1");
        let pos_u2 = p1_text.find("user-msg-2").expect("user-msg-2 present in prompt 1");
        assert!(pos_u1 < pos_u2, "user messages stay FIFO: {p1_text}");
        assert!(!p1_text.contains("bot-reply-1"), "BotReply must not mix into user turn: {p1_text}");
        assert!(!p1_text.contains("bot-reply-2"), "BotReply must not mix into user turn: {p1_text}");

        fixture.actor.on_turn_done(done1, &done_tx).await;
        let done2 = tokio::time::timeout(PROCESS_EXIT, done_rx.recv())
            .await
            .expect("second turn finishes")
            .expect("done2 payload");
        fixture.actor.on_turn_done(done2, &done_tx).await;

        let prompts2 = wait_for_prompts(&fixture.log, 2, "queued BotReply turn").await;
        let p2: Vec<_> = prompts2.iter().filter(|c| c["method"] == "session/prompt").collect();
        assert_eq!(p2.len(), 2, "queued BotReply items ran immediately after user turn");
        let p2_text = p2[1]["params"]["prompt"][0]["text"].as_str().expect("p2 text");
        let pos_r1 = p2_text.find("bot-reply-1").expect("bot-reply-1 delivered");
        let pos_r2 = p2_text.find("bot-reply-2").expect("bot-reply-2 delivered");
        assert!(pos_r1 < pos_r2, "BotReply items stay FIFO: {p2_text}");
        assert!(fixture.actor.queue.is_empty(), "all queued turns drained without starvation");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn actor_next_in_queue_drains_bot_replies_in_fifo_when_no_user_messages_wait() {
        crate::agent::init_runtime();
        let dir = fixture_dir("bot-only-fifo");
        let cfg = turbo_cfg("bot-only-fifo", &dir, None, false);
        let mut fixture = turbo_test_actor(hub(), cfg, &dir, Access::Allow, Some(false)).await;
        fixture.actor.hub.store.save_bot(&fixture.actor.cfg).expect("save bot");

        fixture.actor.queue.push_back(Queued::BotReply(
            crate::chat::team::BotReply::test_reply(Access::Allow)
                .with_request_id("only-1")
                .with_outcome(Ok("only-bot-1".into())),
        ));
        fixture.actor.queue.push_back(Queued::BotReply(
            crate::chat::team::BotReply::test_reply(Access::Allow)
                .with_request_id("only-2")
                .with_outcome(Ok("only-bot-2".into())),
        ));

        let (done_tx, mut done_rx) = mpsc::unbounded_channel();
        fixture.actor.next_in_queue(&done_tx).await;
        let done = tokio::time::timeout(PROCESS_EXIT, done_rx.recv())
            .await
            .expect("bot reply turn finishes")
            .expect("done payload");
        fixture.actor.on_turn_done(done, &done_tx).await;

        let prompts = wait_for_prompts(&fixture.log, 1, "bot-only reply turn").await;
        let p = prompts.iter().find(|c| c["method"] == "session/prompt").expect("prompt");
        let p_text = p["params"]["prompt"][0]["text"].as_str().expect("prompt text");
        let pos_1 = p_text.find("only-bot-1").expect("only-bot-1 present");
        let pos_2 = p_text.find("only-bot-2").expect("only-bot-2 present");
        assert!(pos_1 < pos_2, "FIFO order preserved: {p_text}");
        assert!(fixture.actor.queue.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
