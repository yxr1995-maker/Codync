//! Commands from clients and the queue of turns waiting for the bot.

use super::sign_in::Held;
use super::{
    Actor, CANCEL_GRACE, Cmd, Done, HostTurn, Inflight, NoticeStyle, Queued, RESUME_PROMPT, RoutineCompletion,
};
use crate::agent::fallback::carry::Change;
use crate::agent::own_memory;
use crate::chat::memory;
use crate::chat::work::{self, Failure, Outcome};
use crate::hub::BotStatus;
use crate::store::{Lane, now_ms};
use anyhow::{Result, anyhow};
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
    #[cfg_attr(not(test), expect(clippy::unused_self, reason = "the test build overrides the timeout"))]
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
            Cmd::Routine(id) => self.enqueue(Queued::Routine(id), done_tx).await,
            Cmd::FollowUp(id) => self.enqueue(Queued::FollowUp(id), done_tx).await,
            Cmd::TaskReport(report) => self.enqueue(Queued::TaskReport(report), done_tx).await,
            Cmd::WorkflowStep { step_id } => self.enqueue(Queued::WorkflowStep(step_id), done_tx).await,
            Cmd::WorkflowStop { step_id } => self.stop_workflow(&step_id).await,
            Cmd::Watchdog(stuck) => {
                // A newer look at the thread stands for one still waiting.
                self.queue.retain(|q| !matches!(q, Queued::Watchdog(s) if s.thread() == stuck.thread()));
                self.enqueue(Queued::Watchdog(stuck), done_tx).await;
            }
            Cmd::TaskAnswer { prompt, hops } => self.enqueue(Queued::TaskAnswer { prompt, hops }, done_tx).await,
            Cmd::Send { lane, entry_id, mut text } => {
                // What the user writes to a thread waits behind the turn its card holds: only a press
                // answers a thread's card, and a message neither answers nor ends it.
                if self.cfg.is_thread() || !self.try_decision_message(&lane, &entry_id, &mut text) {
                    self.enqueue(Queued::User { lane, entry_id, text }, done_tx).await;
                }
            }
            Cmd::Steer { entry_id } => self.steer(entry_id).await,
            Cmd::Steered { entry_id, outcome } => self.steer_answered(&entry_id, &outcome, done_tx).await,
            Cmd::Unqueue { entry_id } => self.unqueue(&entry_id),
            Cmd::Group(turn) => {
                // The room asks again: this turn answers for any still waiting there.
                self.queue.retain(|q| !matches!(q, Queued::Group(g) if g.lane == turn.lane));
                self.enqueue(Queued::Group(turn), done_tx).await;
            }
            // A group reply thread works for its room alone: the room's Stop is its Stop, which ends whatever it does
            // (the work a card it raised goes on with too) and marks what waited as cancelled.
            Cmd::CancelGroup { .. } if self.cfg.is_room() => self.stop().await,
            Cmd::CancelGroup { chat } => {
                // Dropping a queued turn's reply tells the room it won't come.
                self.queue.retain(|q| !matches!(q, Queued::Group(g) if g.lane.chat == chat));
                if self.active_group.as_ref().is_some_and(|g| g.lane.chat == chat) {
                    self.cancel_turn().await;
                }
            }
            // A task in its box, so the chat stays free; a bot that needs its chat's tools for it takes it here.
            Cmd::BotRequest(request) if work::boxed(&self.base) => {
                work::add_request(&self.hub, &self.cfg.id, request);
            }
            Cmd::BotRequest(request) => self.enqueue(Queued::BotRequest(request), done_tx).await,
            Cmd::CancelRequest { request_id } => self.cancel_request(&request_id).await,
            Cmd::BotReply(reply) => {
                if self.cfg.is_coord() {
                    let access = reply.access();
                    let hops = reply.hops();
                    self.queue.push_back(Queued::BotReply(reply));
                    if self.turn.is_none() && self.coalesce_deadline.is_none() {
                        let window = crate::chat::team::coord::coalesce_window(&self.hub);
                        tracing::info!(
                            bot = %self.cfg.id,
                            owner = self.cfg.owner(),
                            hops,
                            access = ?access,
                            window_ms = u64::try_from(window.as_millis()).unwrap_or(u64::MAX),
                            queued = self.queue.len(),
                            "coordination track arming BotReply coalesce window"
                        );
                        if window.is_zero() {
                            self.next_in_queue(done_tx).await;
                        } else {
                            self.coalesce_deadline = Some(Instant::now() + window);
                        }
                    }
                } else {
                    self.enqueue(Queued::BotReply(reply), done_tx).await;
                }
            }
            Cmd::Prompt { text, call } => self.enqueue(Queued::Prompt { text, call }, done_tx).await,
            Cmd::SendToUser { text, quote, reply } => {
                let _ = reply.send(self.send_to_user(text, quote));
            }
            Cmd::Ask { data, started_at, deadline, reply } => self.ask(data, started_at, deadline, reply),
            Cmd::Decision { entry_id, choice, by, reply } => {
                if !reply.is_closed() {
                    // A call that just ran out leaves its card open: a press on it is the user's next message.
                    self.expire_abandoned_decisions();
                    let answer = if self.open_card.as_deref() == Some(&entry_id) {
                        self.answer_open_card(&entry_id, &choice, by.as_ref())
                    } else {
                        self.decided(&entry_id, &choice, None, by.as_ref())
                    };
                    let _ = reply.send(answer);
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
            Cmd::Stop => {
                if !self.cfg.is_thread() {
                    let cid = crate::chat::team::coord::id(&self.cfg.id);
                    if self.hub.has_actor(&cid) {
                        let _ = self.hub.send_cmd(&cid, Cmd::Stop);
                    }
                }
                self.stop().await;
            }
            Cmd::Permission { entry_id, option_id } => self.answer_permission(&entry_id, option_id).await,
            Cmd::Approve { title, detail, reply } => self.ask_approval(&title, &detail, reply),
            Cmd::NewSession => {
                if !self.cfg.is_thread() {
                    let cid = crate::chat::team::coord::id(&self.cfg.id);
                    if self.hub.has_actor(&cid) {
                        let _ = self.hub.send_cmd(&cid, Cmd::NewSession);
                    }
                }
                if self.cfg.is_coord() {
                    self.coalesce_deadline = None;
                    let mut dropped = Vec::new();
                    for item in std::mem::take(&mut self.queue) {
                        match item {
                            Queued::BotReply(reply) => dropped.push(reply),
                            other => self.queue.push_back(other),
                        }
                    }
                    if !dropped.is_empty() {
                        crate::chat::team::relayed(&self.hub, &dropped, &[]);
                    }
                }
                // Only the running turn stops: queued messages and follow-ups run in the new session; queued
                // routines still run, each in its own.
                self.cancel_turn().await;
                self.forget_session();
                self.forget_parked();
                self.drop_handoff();
                // Retain and summarize completed exchanges even when the user starts afresh. The chat shows no line
                // for it: the user just confirmed it.
                let _ = self.dreamer.send(memory::DreamEvent::Flush);
            }
            Cmd::Rewind { entry_id, folder, reply } => self.rewind(&entry_id, folder, reply).await,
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
                if self.cfg.is_room() && base.remote_group_workspace.is_none() {
                    base.remote_group_workspace = self.hub.remote_workspace_for(&self.cfg.id);
                }
                // A task thread's folder is its own (`enter_worktree`): its bot's changes (`work::bot_changed`)
                // keep it. A group reply thread answers in its bot's.
                if self.cfg.in_box() {
                    base.cwd.clone_from(&self.base.cwd);
                }
                let old = std::mem::replace(&mut self.base, *base);
                self.versions.ready(&self.hub, &self.base);
                // On its own agent the bot takes the new one; on a fallback it keeps that agent (its step may have
                // moved) until `settle_chain` moves it off one it no longer uses.
                let mut cfg = if crate::agent::fallback::step_of_in(
                    &self.hub.store,
                    &old,
                    &crate::agent::fallback::login::of(&self.cfg),
                ) == Some(0)
                {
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
                    // The size the agent compacts at is read when it starts too (`compaction::agent_compact_at`; one
                    // under Claude Code's minimum, which it ignores, restarts it all the same).
                    || super::compaction::agent_compact_at(&cfg) != super::compaction::agent_compact_at(&self.cfg);
                // Live sessions switch before their next turn (see `fast_mode`); the running turn's mode right away.
                let fast_changed = cfg.fast_mode != self.cfg.fast_mode;
                let mode_changed = cfg.mode != self.cfg.mode;
                // Turbo is a launch flag, not an ACP mode: entering or leaving it needs a new agent process, but
                // Antigravity resumes the same session (`reopen_resume_first`). Other modes switch in place.
                let turbo_changed = super::modes::crosses_turbo(self.cfg.mode.as_deref(), cfg.mode.as_deref());
                // No process may keep the skip-permissions flag after the user leaves Turbo or a ceiling comes down:
                // kill it now, keeping the session for Antigravity's `reopen_resume_first` on the next turn.
                let turbo_ended = self.conn.as_ref().is_some_and(|c| c.turbo)
                    && (!codync_agent::turbo::is_mode(cfg.mode.as_deref())
                        || !self.hub.ceilings.allows_automatic_approval(&cfg.id));
                self.restart_before_turn |= turbo_changed || turbo_ended;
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
                if turbo_ended {
                    let _ = tokio::time::timeout(self.reconfigure_timeout(), self.kill_agent()).await;
                }
                let timeout = self.reconfigure_timeout();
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
            }
            Cmd::Shutdown => return false,
        }
        true
    }

    /// Queues `item`, and starts it right away when the bot is free.
    async fn enqueue(&mut self, item: Queued, done_tx: &mpsc::UnboundedSender<Done>) {
        self.queue.push_back(item);
        if self.turn.is_none() {
            self.next_in_queue(done_tx).await;
        }
    }

    pub(super) async fn stop(&mut self) {
        self.coalesce_deadline = None;
        self.hub.end_turn(&self.cfg.id);
        if let Err(error) = self.hub.routines.cancel_queued(&self.hub.store, &self.cfg.id) {
            tracing::error!(error = format!("{error:#}"), "couldn't cancel queued routines");
        }
        if self.active_routine.is_none() {
            self.hub.routines.release(&self.cfg.id);
        }
        if let Err(error) = self.hub.routines.drop_queued_follow_ups(&self.hub, &self.cfg.id) {
            tracing::error!(error = format!("{error:#}"), "couldn't drop queued follow-ups");
        }
        // Queued messages are dropped too: Stop means "stop everything".
        for queued in std::mem::take(&mut self.queue) {
            match queued {
                Queued::WorkflowStep(step) => {
                    self.hub.workflows.finish(&self.hub, &step, None, None, true);
                }
                // A task's report is news the user still wants.
                Queued::TaskReport(report) => self.queue.push_back(Queued::TaskReport(report)),
                // Its notice keeps the outcome; a host restart doesn't bring back what the user stopped.
                Queued::BotReply(reply) => crate::chat::team::relayed(&self.hub, std::slice::from_ref(&reply), &[]),
                Queued::User { entry_id, .. } => {
                    if let Some(mut e) = self.hub.store.entry(&entry_id) {
                        e.data["status"] = "cancelled".into();
                        self.hub.set_entry(&entry_id, &e.data);
                    }
                }
                _ => {}
            }
        }
        self.cancel_turn().await;
        // A thread whose task waited for a sign-in has no turn to cancel: it no longer needs the user, and its box is
        // looked over again (its task stopped or gave way, so the thread ends).
        if self.turn.is_none() && self.cfg.in_box() && self.hub.runtime(&self.id()).status == BotStatus::NeedsYou {
            self.hub.set_runtime(&self.id(), |r| {
                r.status = BotStatus::Idle;
                r.activity.clear();
            });
            self.turn_over(Outcome::Stopped);
        }
        // Nor does one whose task waits on what its agent runs in the background: that stops with its agent.
        if self.turn.is_none() && self.cfg.in_box() && self.runs_in_background() {
            self.hub.set_runtime(&self.id(), |r| r.background.clear());
            self.kill_agent().await;
            self.turn_over(Outcome::Stopped);
        }
    }

    async fn cancel_request(&mut self, request_id: &str) {
        if work::boxed(&self.base) {
            if let Err(error) = work::stop_request(&self.hub, &self.cfg.id, request_id) {
                tracing::warn!(
                    bot = %self.cfg.id,
                    request = request_id,
                    error = format!("{error:#}"),
                    "couldn't stop boxed bot request"
                );
            }
            return;
        }
        let mut removed = Vec::new();
        let mut kept = std::collections::VecDeque::with_capacity(self.queue.len());
        while let Some(item) = self.queue.pop_front() {
            match item {
                Queued::BotRequest(req) if req.request_id() == request_id => removed.push(req),
                other => kept.push_back(other),
            }
        }
        self.queue = kept;
        for req in removed {
            req.cancel();
        }
        if self.active_request.as_ref().is_some_and(|req| req.request_id() == request_id) {
            self.cancel_turn().await;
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

    /// A turbo process is a permission boundary: a turn may only reuse it while the bot's own mode and this turn's
    /// ceiling still allow it, and it may only start a new one when the official CLI can carry the flag. A restricted
    /// process left by a ceiling turn is retired the same way once a turn may use Turbo again, so the process setup
    /// starts a Turbo one instead of reusing a process the bot's mode no longer describes.
    pub(super) async fn enforce_turn_turbo_boundary(&mut self) {
        let current = self.conn.as_ref().is_some_and(|c| c.turbo);
        let wanted = super::modes::turbo_process_wanted(&self.cfg, &self.hub, current);
        let acp = self.conn.as_ref().filter(|c| c.turbo != wanted).map(|c| c.acp.clone());
        if let Some(acp) = acp {
            tracing::info!(
                bot = %self.cfg.id,
                current,
                wanted,
                "retiring an agent process across a Turbo permission boundary"
            );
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

    pub(super) async fn next_in_queue(&mut self, done_tx: &mpsc::UnboundedSender<Done>) {
        // A rewind stopped the turn that just ended: it goes first, and takes what waited after its message.
        self.finish_rewind().await;
        if self.turn.is_none() && std::mem::take(&mut self.restart_after_turn) {
            self.restart_agent().await;
        }
        self.coalesce_deadline = None;
        let main = Lane::main(&self.cfg.id);
        while self.turn.is_none() && self.routine_completion.is_none() && !self.queue.is_empty() {
            // What the rest of the queue works on is the user's, or this computer's own: only a bot request and
            // bot replies carry another computer's text.
            self.hub.ceilings.set(&self.cfg.id, Access::Allow);
            let Some(idx) = select_next_index(&self.queue, &mut self.user_priority_streak) else {
                break;
            };
            match self.queue.get(idx) {
                Some(Queued::WorkflowStep(_)) => {
                    let Some(Queued::WorkflowStep(id)) = self.queue.remove(idx) else {
                        unreachable!("selected item is a workflow step")
                    };
                    self.active_workflow = Some(id.clone());
                    match crate::workflows::agent_begin(&self.hub, &id) {
                        Ok(Some(prepared)) => {
                            self.routine_deadline = Some(Instant::now() + prepared.timeout);
                            let result = self.start_turn(prepared.lane, &[], &prepared.prompt, false, done_tx).await;
                            if let Err(error) = result {
                                self.routine_deadline = None;
                                self.hub.workflows.finish(&self.hub, &id, None, Some(&format!("{error:#}")), false);
                                self.active_workflow = None;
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
                Some(Queued::Routine(_)) => {
                    let Some(Queued::Routine(id)) = self.queue.remove(idx) else {
                        unreachable!("selected item is a routine")
                    };
                    self.active_routine = Some(id.clone());
                    self.routine_timed_out = false;
                    match self.hub.routines.begin(&self.hub, &self.cfg.id, &id) {
                        Ok(Some(prepared)) => {
                            self.routine_deadline = Some(Instant::now() + prepared.timeout);
                            let result = self.start_turn(prepared.lane, &[], &prepared.prompt, false, done_tx).await;
                            if let Err(error) = result {
                                self.start_error(error, done_tx).await;
                            }
                        }
                        Ok(None) => {
                            self.active_routine = None;
                            self.hub.routines.release(&self.cfg.id);
                        }
                        Err(error) => {
                            let why = crate::routines::could_not_start(format_args!("{error:#}"));
                            self.finish_routine(crate::routines::Status::Failed, Some(why), None);
                        }
                    }
                }
                Some(Queued::BotRequest(_)) => {
                    let Some(Queued::BotRequest(mut request)) = self.queue.remove(idx) else {
                        unreachable!("selected item is a bot request")
                    };
                    if self.cfg.is_room() {
                        self.cfg.remote_group_workspace = self.hub.remote_workspace_for(&self.cfg.id);
                        if self.conn.is_some() && self.launched_remote_workspace != self.cfg.remote_group_workspace {
                            self.restart_before_turn = true;
                        }
                    }
                    let ids = [request.entry_id.clone()];
                    let prompt = request.prompt.clone();
                    self.hub.ceilings.set(&self.cfg.id, request.access());
                    self.enforce_turn_turbo_boundary().await;
                    request.mark_started();
                    self.active_request = Some(request);
                    let result = self.start_turn(main.clone(), &ids, &prompt, false, done_tx).await;
                    if let Err(e) = result {
                        self.start_error(e, done_tx).await;
                    }
                }
                Some(Queued::BotReply(_)) => {
                    // Replies that came in while the bot worked or within the coalescing window are one turn, keeping
                    // different Access ceilings strictly isolated.
                    let replies = take_matching_replies(&mut self.queue, idx);
                    let access = replies.first().map_or(Access::Allow, crate::chat::team::BotReply::access);
                    self.hub.ceilings.set(&self.cfg.id, access);
                    self.enforce_turn_turbo_boundary().await;
                    self.reply_hops = replies.iter().map(crate::chat::team::BotReply::hops).max();
                    tracing::info!(
                        bot = %self.cfg.id,
                        coord = self.cfg.is_coord(),
                        access = ?access,
                        hops = self.reply_hops.unwrap_or(0),
                        coalesced = replies.len(),
                        remaining = self.queue.len(),
                        "dispatching BotReply batch"
                    );
                    let prompt = crate::chat::team::reply_prompt(&replies, access);
                    let result = self.start_turn(main.clone(), &[], &prompt, false, done_tx).await;
                    let started = result.is_ok();
                    if let Err(e) = result {
                        self.start_error(e, done_tx).await;
                    }
                    // Only once the agent has the prompt (or the turn failed where the user sees it): a host restart
                    // before that relays them again from their notices. From then on a restart resumes the turn: the
                    // one write that takes them also marks it running.
                    let running = (started && self.resumes()).then(|| self.inflight_row(true));
                    crate::chat::team::relayed(&self.hub, &replies, running.as_slice());
                }
                Some(Queued::TaskReport(_)) => {
                    // Reports that came in while the bot worked are one turn, as replies are.
                    let mut reports = Vec::new();
                    while let Some(Queued::TaskReport(_)) = self.queue.get(idx) {
                        if let Some(Queued::TaskReport(report)) = self.queue.remove(idx) {
                            reports.push(report);
                        }
                    }
                    self.host_turn = Some(HostTurn::TaskReport);
                    let hops = reports.iter().map(|r| r.hops).max().unwrap_or(0);
                    let prompt = work::report_prompt(&reports);
                    self.reports = reports;
                    match self.start_turn(main.clone(), &[], &prompt, false, done_tx).await {
                        // A task this turn adds carries the chain on.
                        Ok(()) => self.hub.work.answering(&self.cfg.id, hops),
                        Err(e) => self.start_error(e, done_tx).await,
                    }
                }
                Some(Queued::Watchdog(_)) => {
                    let Some(Queued::Watchdog(stuck)) = self.queue.remove(idx) else {
                        unreachable!("selected item is a watchdog")
                    };
                    // The task ended or was set aside while this waited: nothing is left to look at.
                    let Some((prompt, hops)) = stuck.turn(&self.hub.store, &self.cfg.id) else { continue };
                    self.host_turn = Some(HostTurn::Watchdog);
                    match self.start_turn(main.clone(), &[], &prompt, false, done_tx).await {
                        // A task this turn adds carries the chain on, as a report's turn does.
                        Ok(()) => self.hub.work.answering(&self.cfg.id, hops),
                        Err(e) => self.start_error(e, done_tx).await,
                    }
                }
                Some(Queued::TaskAnswer { .. }) => {
                    let Some(Queued::TaskAnswer { prompt, hops }) = self.queue.remove(idx) else {
                        unreachable!("selected item is a thread's answer")
                    };
                    self.host_turn = Some(HostTurn::TaskAnswer);
                    match self.start_turn(main.clone(), &[], &prompt, false, done_tx).await {
                        // A task this turn adds carries the chain on, as a report's turn does.
                        Ok(()) => self.hub.work.answering(&self.cfg.id, hops),
                        Err(e) => self.start_error(e, done_tx).await,
                    }
                }
                Some(Queued::Prompt { .. }) => {
                    let Some(Queued::Prompt { text, call }) = self.queue.remove(idx) else {
                        unreachable!("selected item is a prompt")
                    };
                    self.host_turn = Some(HostTurn::Opening);
                    self.prompt_call = call;
                    if let Err(e) = self.start_turn(main.clone(), &[], &text, false, done_tx).await {
                        self.start_error(e, done_tx).await;
                    }
                }
                Some(Queued::FollowUp(_)) => {
                    let Some(Queued::FollowUp(id)) = self.queue.remove(idx) else {
                        unreachable!("selected item is a follow-up")
                    };
                    match self.hub.routines.begin_follow_up(&self.hub, &self.cfg.id, &id) {
                        Ok(Some(prompt)) => {
                            self.host_turn = Some(HostTurn::FollowUp);
                            if let Err(e) = self.start_turn(main.clone(), &[], &prompt, false, done_tx).await {
                                self.start_error(e, done_tx).await;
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
                    let Some(Queued::Group(mut turn)) = self.queue.remove(idx) else {
                        unreachable!("selected item is a group turn")
                    };
                    // A newer message in the room (or Stop) ended the room turn that queued this.
                    if turn.reply.is_closed() || !self.hub.groups.current(&turn.lane, turn.epoch) {
                        continue;
                    }
                    if let Err(error) = crate::chat::group::refresh(&self.hub, &mut turn, self.cfg.owner()) {
                        tracing::warn!(bot = self.cfg.id, error = format!("{error:#}"), "room turn dropped");
                        continue;
                    }
                    if self.cfg.is_room() {
                        let next_ws =
                            turn.remote_workspace.clone().or_else(|| self.hub.remote_workspace_for(&self.cfg.id));
                        self.cfg.remote_group_workspace = next_ws;
                        if self.conn.is_some() && self.launched_remote_workspace != self.cfg.remote_group_workspace {
                            self.restart_before_turn = true;
                        }
                    }
                    let (lane, prompt) = (turn.lane.clone(), turn.prompt.clone());
                    self.active_group = Some(turn);
                    let result = self.start_turn(lane, &[], &prompt, false, done_tx).await;
                    if let Err(e) = result {
                        self.start_error(e, done_tx).await;
                    }
                }
                Some(Queued::Compact { .. }) => {
                    let Some(Queued::Compact { idle }) = self.queue.remove(idx) else {
                        unreachable!("selected item is a compaction")
                    };
                    self.start_compaction(idle, done_tx).await;
                }
                Some(Queued::User { lane, .. }) => {
                    let lane = lane.clone();
                    let mut batch = Vec::new();
                    while let Some(Queued::User { lane: l, .. }) = self.queue.get(idx)
                        && *l == lane
                    {
                        if let Some(Queued::User { entry_id, text, .. }) = self.queue.remove(idx) {
                            batch.push((entry_id, text));
                        }
                    }
                    let ids: Vec<String> = batch.iter().map(|(id, _)| id.clone()).collect();
                    let text = batch.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n\n");
                    // A handoff waiting in the chat starts a new conversation with this message, as does one already taken
                    // for a turn that couldn't start.
                    if lane == main {
                        self.handoff = self.take_handoff().or_else(|| self.handoff.take());
                    }
                    if let Err(e) = self.start_turn(lane, &ids, &text, false, done_tx).await {
                        self.start_error(e, done_tx).await;
                    }
                }
                None => {}
            }
        }
    }

    pub(super) fn start_failed(&mut self, e: &anyhow::Error) {
        if self.turn.is_some() {
            self.report_turn(false, Some(e), "start_failed");
        }
        let why = crate::routines::could_not_start(format_args!("{e:#}"));
        self.finish_routine(crate::routines::Status::Failed, Some(why), None);
        self.complete_request(Err(crate::chat::team::no_reply::not_started(format_args!("{e:#}"))), false);
        self.complete_group(Err(anyhow!("couldn't start: {e:#}")));
        if !self.invite_sign_in(e) {
            // `{:#}` keeps the reason ("starting `npx …`: EACCES"), not just "agent process exited".
            self.failure_notice(e, &format!("Couldn't start the agent: {e:#}"), "start_failed");
        }
        let goes_on = self.end_task(|| Outcome::not_started(e));
        self.forget_tried();
        // What the chain carried in (a recap, a takeover) was this turn's; the user's handoff waits for the next.
        self.relay.carried = None;
        self.turn = None;
        self.turn_deadline = None;
        self.turn_timed_out = false;
        self.last_progress = None;
        self.turn_silent_timed_out = false;
        self.reply_hops = None;
        self.end_host_turn(false);
        memory::turns::drop_turn(&self.cfg.id);
        if self.routine_completion.is_none() {
            self.set_inflight(false);
        }
        let needs = goes_on.as_ref().and_then(Held::needs);
        self.hub.set_runtime(&self.id(), |r| {
            r.status = if needs.is_some() { BotStatus::NeedsYou } else { BotStatus::Failed };
            r.activity = needs.unwrap_or_else(|| "Couldn't start".into());
            r.started_at = None;
            r.lane = None;
            r.message = None;
            r.session = None;
        });
        self.wait_for_sign_in(goes_on.as_ref());
        self.hub.end_turn(&self.cfg.id);
    }

    /// The host-started turn is over; what it was, for the turn's end to act on. `answered`: the agent ended it
    /// with a reply of its own.
    pub(super) fn end_host_turn(&mut self, answered: bool) -> Option<HostTurn> {
        let ended = self.host_turn.take();
        match ended {
            Some(HostTurn::FollowUp) => self.hub.routines.end_follow_up(&self.cfg.id),
            Some(HostTurn::TaskReport) => self.reports_over(answered),
            Some(HostTurn::Opening | HostTurn::Watchdog | HostTurn::TaskAnswer) | None => {}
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
        let tasks: Vec<String> = reports.into_iter().map(|report| report.task).collect();
        work::reported(&self.hub, &self.cfg.id, &tasks);
    }

    /// The turn is over, however it ended (or never began): a thread's task says how and its bot gets the report;
    /// the tasks a bot added in the turn may start. Whether the thread's task goes on with what the turn left running
    /// instead, which then stays as it is ([`work::finished`]).
    pub(super) fn turn_over(&mut self, outcome: Outcome) -> bool {
        if self.cfg.in_box() {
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
            request.complete(result, cancelled);
        }
    }

    pub(super) fn complete_group(&mut self, result: Result<Option<String>>) {
        if let Some(turn) = self.active_group.take() {
            let _ = turn.reply.send(result);
        }
    }

    pub(super) fn finish_routine(
        &mut self,
        status: crate::routines::Status,
        detail: Option<String>,
        text: Option<String>,
    ) {
        if let Some(id) = self.active_routine.take() {
            // The deadline also covers a session setup that ran out the clock before any turn began.
            let timed_out = self.routine_timed_out || self.routine_deadline.is_some_and(|d| Instant::now() >= d);
            self.routine_completion = Some(RoutineCompletion { id, status, detail, text, timed_out });
            self.routine_deadline = None;
            self.retry_routine_completion();
        }
    }

    /// If SQLite is temporarily unavailable, keep the result and block this
    /// actor's next turn until the durable completion has been saved.
    pub(super) fn retry_routine_completion(&mut self) -> bool {
        let Some(completion) = &self.routine_completion else {
            return true;
        };
        let ran = crate::routines::Ran { timed_out: completion.timed_out, thread: None };
        match self.hub.routines.complete(
            &self.hub,
            &completion.id,
            completion.status,
            completion.detail.clone(),
            completion.text.clone(),
            &ran,
        ) {
            Ok(()) => {
                // A finished run's session is never resumed.
                let slot = crate::routines::session_slot(&completion.id);
                self.routine_completion = None;
                self.set_session(Some(&slot), None);
                true
            }
            Err(error) => {
                tracing::error!(
                    error = format!("{error:#}"),
                    run = completion.id,
                    "couldn't save routine result; will retry"
                );
                false
            }
        }
    }

    /// Grok Bot's upgrade resume: the previous host process stopped mid-turn, so
    /// the agent is told, in the same session, to finish without redoing steps.
    pub(super) async fn resume_interrupted(&mut self, lane: Lane, done_tx: &mpsc::UnboundedSender<Done>) {
        let follow_up = Inflight::load(&self.hub.store, &self.cfg.id)
            .and_then(|turn| turn.follow_up)
            .filter(|_| self.active_routine.is_none());
        self.set_inflight(false);
        let slot = self.slot();
        if self.session_for(slot.as_deref()).is_none() {
            self.finish_routine(
                crate::routines::Status::Interrupted,
                Some("No saved agent session is available".into()),
                None,
            );
            self.turn_over(Outcome::Failed(Failure::Restart, work::CUT_OFF.into()));
            return;
        }
        let prompt = if self.active_routine.is_some() {
            format!(
                "{RESUME_PROMPT} This is still a scheduled routine run. If its instruction permits silence and there is nothing to report, return exactly (pass)."
            )
        } else if let Some(chain) = follow_up {
            // Still the follow-up's turn: a `(pass)` stays silent and alerts no one, and a follow-up it sets
            // continues the chain it was in.
            self.host_turn = Some(HostTurn::FollowUp);
            self.hub.routines.resume_follow_up(&self.cfg.id, chain);
            format!(
                "{RESUME_PROMPT} This is still the follow-up you set for yourself. If there is nothing worth telling the user yet, return exactly (pass)."
            )
        } else {
            RESUME_PROMPT.to_owned()
        };
        if let Err(e) = self.start_turn(lane, &[], &prompt, true, done_tx).await {
            self.start_failed(&e);
        }
    }

    /// Whether a host restart resumes the turn starting now. A bot request or room turn isn't (the room that waited is
    /// gone): a request's persisted notices are marked interrupted instead of silently repeating work. Nor is a call's
    /// opening (the call is over). A reply turn is, and so is a follow-up, which is gone from the list by now. A turn
    /// under a network rule's ceiling isn't: the ceiling doesn't outlive the host, and the turn that resumed it would
    /// work on the sender's text as the bot is set. Nor is a workflow step: its run doesn't outlive the host.
    pub(super) fn resumes(&self) -> bool {
        self.active_request.is_none()
            && !self.hub.ceilings.holds(&self.cfg.id)
            && self.active_group.is_none()
            && self.active_routine.is_none()
            && self.host_turn.is_none_or(HostTurn::resumed)
            && self.active_workflow.is_none()
    }

    /// Marks a turn in the bot's own chat as running across host restarts (see [`Self::resume_interrupted`]); a
    /// follow-up's turn is marked as one, with its place in its chain.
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
            Inflight { started: now_ms(), follow_up }
        });
        Inflight::row(&self.cfg.id, turn)
    }
}

/// Maximum consecutive user-priority dequeues (`User` / `TaskAnswer`) before yielding one turn to waiting
/// background queue items so routines, follow-ups, and reports never starve.
pub(super) const USER_PRIORITY_STREAK_CAP: u8 = 3;

impl Queued {
    fn is_user_priority(&self) -> bool {
        matches!(self, Self::User { .. } | Self::TaskAnswer { .. })
    }

    fn is_background(&self) -> bool {
        matches!(
            self,
            Self::Routine(_)
                | Self::FollowUp(_)
                | Self::TaskReport(_)
                | Self::WorkflowStep(_)
                | Self::Watchdog(_)
                | Self::Prompt { .. }
                | Self::BotRequest(_)
                | Self::BotReply(_)
        )
    }
}

pub(super) fn select_next_index(queue: &std::collections::VecDeque<Queued>, streak: &mut u8) -> Option<usize> {
    if queue.is_empty() {
        return None;
    }
    let prio_idx = queue.iter().position(Queued::is_user_priority);
    let bg_idx = queue.iter().position(Queued::is_background);
    if let (Some(p), Some(b)) = (prio_idx, bg_idx) {
        if *streak >= USER_PRIORITY_STREAK_CAP {
            *streak = 0;
            return Some(b);
        }
        if p <= b || queue[0].is_background() {
            *streak = streak.saturating_add(1);
            return Some(p);
        }
    }
    if bg_idx.is_none() || queue[0].is_background() {
        *streak = 0;
    } else if queue[0].is_user_priority() {
        *streak = streak.saturating_add(1);
    }
    Some(0)
}

pub(super) fn take_matching_replies(
    queue: &mut std::collections::VecDeque<Queued>,
    idx: usize,
) -> Vec<crate::chat::team::BotReply> {
    let Some(Queued::BotReply(first)) = queue.remove(idx) else {
        unreachable!("selected item is a bot reply");
    };
    let access = first.access();
    let mut replies = vec![first];
    let mut i = 0;
    while i < queue.len() {
        if matches!(queue.get(i), Some(Queued::BotReply(next)) if next.access() == access) {
            if let Some(Queued::BotReply(reply)) = queue.remove(i) {
                replies.push(reply);
            }
        } else {
            i += 1;
        }
    }
    replies
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt;
    use crate::agent::bot::synthetic_cursor_end;
    use crate::agent::bot::{BotHandle, Reacted, Seg, launch};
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
    fn turbo_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("codync-turbo-boundary-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create the fixture folder");
        dir
    }

    #[cfg(unix)]
    async fn wait_for_process_exit(pid: u32) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                // SAFETY: signal 0 only checks that the old ACP process still exists.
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

    #[cfg(unix)]
    fn turbo_cfg(id: &str, cwd: &std::path::Path, thread_of: Option<&str>) -> crate::store::BotConfig {
        let mut cfg = bot(id, "Turbo", &cwd.to_string_lossy());
        cfg.backend = "antigravity".into();
        cfg.command = None;
        cfg.mode = Some(codync_agent::turbo::TURBO.into());
        cfg.thread_of = thread_of.map(str::to_owned);
        cfg
    }

    #[cfg(unix)]
    fn read_log(path: &std::path::Path) -> Vec<serde_json::Value> {
        if !path.exists() {
            return Vec::new();
        }
        std::fs::read_to_string(path)
            .expect("read ACP log")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("one ACP call"))
            .collect()
    }

    #[cfg(unix)]
    async fn wait_for_boundary_log(path: &std::path::Path, label: &str) -> Vec<serde_json::Value> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let log = read_log(path);
                if log.iter().any(|call| call["method"] == "session/prompt") {
                    return log;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{label}: no prompt reached an ACP process"))
    }

    #[cfg(unix)]
    async fn wait_for_prompt_count(path: &std::path::Path, count: usize, label: &str) -> Vec<serde_json::Value> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let log = read_log(path);
                if log.iter().filter(|call| call["method"] == "session/prompt").count() >= count {
                    return log;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{label}: a new prompt never reached an ACP process"))
    }

    #[cfg(unix)]
    fn assert_boundary_log(log: &[serde_json::Value], label: &str) {
        assert!(
            log.iter().any(|c| c["method"] == "session/prompt" && c["turbo"] == false),
            "{label}: the restricted turn never reached a non-Turbo process: {log:?}"
        );
        let prompts = log.iter().filter(|c| c["method"] == "session/prompt").collect::<Vec<_>>();
        assert!(
            prompts.iter().all(|c| c["turbo"] == false),
            "{label}: a prompt reached a process with --dangerously-skip-permissions: {log:?}"
        );
        assert!(
            log.iter().any(|c| c["method"] == "session/resume" && c["turbo"] == false),
            "{label}: the restricted process did not resume the session: {log:?}"
        );
    }

    #[cfg(unix)]
    async fn assert_request_boundary(access: Access) {
        crate::agent::init_runtime();
        let dir = turbo_dir("request");
        let cfg = turbo_cfg("turbo-request", &dir, None);
        let hub = hub();
        let mut fixture =
            super::super::test_support::turbo_test_actor(hub.clone(), cfg, &dir, Access::Allow, true).await;
        let old_pid = fixture.actor.conn.as_ref().and_then(|c| c.acp.pid()).expect("the old process has a pid");
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        let request = crate::chat::team::BotRequest::test_request(&hub, "restricted prompt", access);
        fixture.actor.queue.push_back(Queued::BotRequest(request));
        fixture.actor.next_in_queue(&done_tx).await;
        wait_for_process_exit(old_pid).await;
        assert!(fixture.actor.conn.as_ref().is_none_or(|c| !c.turbo), "the Turbo process was retired");
        let log = wait_for_boundary_log(&fixture.log, "BotRequest").await;
        assert_boundary_log(&log, "BotRequest");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_request_held_to_ask_retires_the_turbo_process() {
        assert_request_boundary(Access::Ask).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_request_held_to_auto_retires_the_turbo_process() {
        assert_request_boundary(Access::Auto).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_local_turn_after_an_auto_request_restores_the_turbo_process() {
        crate::agent::init_runtime();
        let dir = turbo_dir("restore");
        let cfg = turbo_cfg("turbo-restore", &dir, None);
        let hub = hub();
        let mut fixture =
            super::super::test_support::turbo_test_actor(hub.clone(), cfg, &dir, Access::Allow, true).await;
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture.actor.queue.push_back(Queued::BotRequest(crate::chat::team::BotRequest::test_request(
            &hub,
            "restricted prompt",
            Access::Auto,
        )));
        fixture.actor.next_in_queue(&done_tx).await;
        let log = wait_for_boundary_log(&fixture.log, "restricted request").await;
        assert_boundary_log(&log, "restricted request");
        let prompts = log.iter().filter(|call| call["method"] == "session/prompt").count();
        fixture.actor.turn = None;
        fixture.actor.active_request = None;

        fixture.actor.queue.push_back(Queued::User {
            lane: Lane::main(&fixture.actor.cfg.id),
            entry_id: "local".into(),
            text: "local prompt".into(),
        });
        fixture.actor.next_in_queue(&done_tx).await;
        let log = wait_for_prompt_count(&fixture.log, prompts + 1, "local turn").await;
        assert!(
            log.iter().any(|c| c["method"] == "session/prompt" && c["turbo"] == true),
            "the local turn did not restore the Turbo process: {log:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_idle_turbo_bot_degrades_for_auto_then_restores_turbo_locally() {
        crate::agent::init_runtime();
        let dir = turbo_dir("idle-auto-restore");
        let cfg = turbo_cfg("turbo-idle", &dir, None);
        let hub = hub();
        let mut fixture =
            super::super::test_support::idle_turbo_test_actor(hub.clone(), cfg, &dir, Access::Allow).await;
        assert!(fixture.actor.conn.is_none(), "the fixture starts without an agent process");
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture.actor.queue.push_back(Queued::BotRequest(crate::chat::team::BotRequest::test_request(
            &hub,
            "restricted prompt",
            Access::Auto,
        )));
        fixture.actor.next_in_queue(&done_tx).await;
        let log = wait_for_prompt_count(&fixture.log, 1, "Auto request from idle").await;
        let prompts = log.iter().filter(|call| call["method"] == "session/prompt").collect::<Vec<_>>();
        assert_eq!(prompts.len(), 1, "one restricted prompt reached the new process: {log:?}");
        assert_eq!(prompts[0]["turbo"], false, "the Auto request must not start Turbo: {log:?}");
        assert!(fixture.actor.conn.as_ref().is_some_and(|c| !c.turbo), "the new process is restricted");

        fixture.actor.turn = None;
        fixture.actor.active_request = None;
        fixture.actor.queue.push_back(Queued::User {
            lane: Lane::main(&fixture.actor.cfg.id),
            entry_id: "local".into(),
            text: "local prompt".into(),
        });
        fixture.actor.next_in_queue(&done_tx).await;
        let log = wait_for_prompt_count(&fixture.log, 2, "local turn from idle").await;
        let prompts = log.iter().filter(|call| call["method"] == "session/prompt").collect::<Vec<_>>();
        assert_eq!(prompts.len(), 2, "the local turn reached a process: {log:?}");
        assert_eq!(prompts[0]["turbo"], false, "the Auto request stayed restricted: {log:?}");
        assert_eq!(prompts[1]["turbo"], true, "the local turn restored Turbo: {log:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_restricted_process_is_retired_before_a_turbo_turn() {
        crate::agent::init_runtime();
        let dir = turbo_dir("restricted-to-turbo");
        let cfg = turbo_cfg("turbo-from-restricted", &dir, None);
        let hub = hub();
        let mut fixture = super::super::test_support::turbo_test_actor(hub, cfg, &dir, Access::Allow, false).await;
        let old_pid = fixture.actor.conn.as_ref().and_then(|c| c.acp.pid()).expect("the restricted process has a pid");
        assert!(fixture.actor.conn.as_ref().is_some_and(|c| !c.turbo));

        fixture.actor.enforce_turn_turbo_boundary().await;

        wait_for_process_exit(old_pid).await;
        assert!(fixture.actor.conn.is_none(), "the restricted process was retired");
        assert!(fixture.actor.restart_before_turn, "the next session setup starts the Turbo process");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_turbo_process_stays_for_a_local_turn() {
        crate::agent::init_runtime();
        let dir = turbo_dir("local-turbo");
        let cfg = turbo_cfg("turbo-local", &dir, None);
        let hub = hub();
        let mut fixture = super::super::test_support::turbo_test_actor(hub, cfg, &dir, Access::Allow, true).await;
        let pid = fixture.actor.conn.as_ref().and_then(|c| c.acp.pid()).expect("the Turbo process has a pid");

        fixture.actor.enforce_turn_turbo_boundary().await;

        assert!(fixture.actor.conn.as_ref().is_some_and(|c| c.turbo), "the local turn keeps its Turbo process");
        assert!(!fixture.actor.restart_before_turn, "no restart is needed for a local turn");
        assert_eq!(fixture.actor.conn.as_ref().and_then(|c| c.acp.pid()), Some(pid));
    }

    #[cfg(unix)]
    async fn assert_reply_boundary(access: Access) {
        crate::agent::init_runtime();
        let dir = turbo_dir("reply");
        let cfg = turbo_cfg("turbo-reply", &dir, None);
        let hub = hub();
        let mut fixture = super::super::test_support::turbo_test_actor(hub, cfg, &dir, Access::Allow, true).await;
        let old_pid = fixture.actor.conn.as_ref().and_then(|c| c.acp.pid()).expect("the old process has a pid");
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture.actor.queue.push_back(Queued::BotReply(crate::chat::team::BotReply::test_reply(access)));
        fixture.actor.next_in_queue(&done_tx).await;
        wait_for_process_exit(old_pid).await;
        assert!(fixture.actor.conn.as_ref().is_none_or(|c| !c.turbo), "the Turbo process was retired");
        let log = wait_for_boundary_log(&fixture.log, "BotReply").await;
        assert_boundary_log(&log, "BotReply");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_reply_held_to_ask_retires_the_turbo_process() {
        assert_reply_boundary(Access::Ask).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_reply_held_to_auto_retires_the_turbo_process() {
        assert_reply_boundary(Access::Auto).await;
    }

    #[cfg(unix)]
    async fn assert_thread_boundary(access: Access) {
        crate::agent::init_runtime();
        let dir = turbo_dir("thread");
        let owner = turbo_cfg("turbo-owner", &dir, None);
        let thread = turbo_cfg("thread-turbo", &dir, Some(&owner.id));
        let hub = hub();
        hub.store.save_bot(&owner).expect("save owner bot");
        let mut fixture = super::super::test_support::turbo_test_actor(hub, thread, &dir, Access::Allow, true).await;
        let old_pid = fixture.actor.conn.as_ref().and_then(|c| c.acp.pid()).expect("the old process has a pid");
        let task: serde_json::Value = serde_json::from_value(json!({
            "id": "task-1",
            "title": "Restricted thread turn",
            "brief": "restricted prompt",
            "source": {"kind": "request"},
            "status": "working",
            "order": 0,
            "createdAt": 0,
            "thread": fixture.actor.cfg.id,
        }))
        .expect("valid task");
        hub_test_tasks(&fixture.actor, &owner.id, task);
        fixture.actor.hub.work.requests.locked().insert(
            "task-1".into(),
            crate::chat::team::BotRequest::test_request(&fixture.actor.hub, "restricted prompt", access),
        );
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        fixture
            .actor
            .start_turn(Lane::main(&fixture.actor.cfg.id), &[], "restricted prompt", false, &done_tx)
            .await
            .expect("thread turn starts");
        wait_for_process_exit(old_pid).await;
        assert!(fixture.actor.conn.as_ref().is_none_or(|c| !c.turbo), "the Turbo process was retired");
        let log = wait_for_boundary_log(&fixture.log, "Thread").await;
        assert_boundary_log(&log, "Thread");
    }

    #[cfg(unix)]
    fn hub_test_tasks(actor: &Actor, owner: &str, task: serde_json::Value) {
        actor.hub.store.kv_set(&format!("work.{owner}"), &serde_json::json!([task]).to_string()).expect("save tasks");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_thread_held_to_ask_retires_the_turbo_process() {
        assert_thread_boundary(Access::Ask).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_thread_held_to_auto_retires_the_turbo_process() {
        assert_thread_boundary(Access::Auto).await;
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
            active_routine: None,
            active_workflow: None,
            routine_deadline: None,
            routine_timed_out: false,
            routine_completion: None,
            turn_deadline: None,
            turn_timed_out: false,
            last_progress: None,
            turn_silent_timed_out: false,
            turn_text_seen: codync_agent::acp::refusal::PromptText::default(),
            no_text_retried: false,
            transient_start_retries: 0,
            session_fresh: false,
            unfiled: crate::agent::bot::codex_section::Unfiled::default(),
            profile_resend: std::collections::HashSet::new(),
            compacting: None,
            raw_prompt: false,
            handoff: None,
            compaction_notice: None,
            applied_system: std::collections::HashMap::new(),
            dreamer: mpsc::unbounded_channel().0,
            turn_text: None,
            versions: crate::agent::versions::Saves::default(),
            turn_entries: Vec::new(),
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
            active_request: None,
            task_source: work::Source::Bot,
            reply_hops: None,
            host_turn: None,
            reports: Vec::new(),
            prompt_call: None,
            seg: Seg::None,
            tools: std::collections::HashMap::new(),
            detached_before: None,
            agent_turn: None,
            done_tx: None,
            plan_entry: None,
            last_text: None,
            sent: Vec::new(),
            reacted: Reacted::No,
            joined: false,
            unheard: Vec::new(),
            files: crate::agent::bot::files::FileShares::default(),
            perms: std::collections::HashMap::new(),
            asked: std::collections::HashMap::new(),
            open_card: None,
            stop_requested: false,
            stopped_for_message: false,
            cancel_deadline: None,
            exit_tail: None,
            agent_error: None,
            restart_before_turn: false,
            restart_when_free: false,
            restart_after_turn: false,
            launched_remote_workspace: None,
            fast_support: codync_agent::config::FastModeSupport::default(),
            idle_checked: Instant::now(),
            relay: crate::agent::bot::fallback::Relay::default(),
            prompt_id: None,
            switch_timeout_override: Some(Duration::from_millis(200)),
            rewinding: None,
            coalesce_deadline: None,
            user_priority_streak: 0,
        };
        let handle = BotHandle { tx: tx.clone(), task: tokio::spawn(actor.run(rx, None, None)), is_test_stub: false };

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

    #[test]
    fn user_and_task_answer_priority_preempt_background_with_batching_and_anti_starvation() {
        use codync_network::Access;

        let main = Lane::main("a");
        let other = Lane::main("b");
        let mut queue = std::collections::VecDeque::from([
            Queued::Routine("r1".into()),
            Queued::FollowUp("f1".into()),
            Queued::User { lane: main.clone(), entry_id: "e1".into(), text: "u1".into() },
            Queued::User { lane: main.clone(), entry_id: "e2".into(), text: "u2".into() },
            Queued::User { lane: other.clone(), entry_id: "e3".into(), text: "other".into() },
            Queued::TaskAnswer { prompt: "ans".into(), hops: 1 },
            Queued::BotReply(crate::chat::team::BotReply::for_test("req1", "b", "r1", 0, Access::Allow)),
        ]);
        let mut streak = 0u8;

        // 1) User preempts Routine & FollowUp; consecutive same-lane User messages drain as one batch.
        let idx = select_next_index(&queue, &mut streak).expect("first selection");
        assert_eq!(idx, 2);
        assert_eq!(streak, 1);
        let mut batch = Vec::new();
        while let Some(Queued::User { lane, .. }) = queue.get(idx)
            && *lane == main
        {
            if let Some(Queued::User { text, .. }) = queue.remove(idx) {
                batch.push(text);
            }
        }
        assert_eq!(batch, ["u1", "u2"]);

        // 2) Next priority item is `other` lane User (streak = 2).
        let idx = select_next_index(&queue, &mut streak).expect("second selection");
        assert_eq!(streak, 2);
        assert!(matches!(queue.remove(idx), Some(Queued::User { text, .. }) if text == "other"));

        // 3) TaskAnswer preempts Routine & FollowUp too (streak = 3 == USER_PRIORITY_STREAK_CAP).
        let idx = select_next_index(&queue, &mut streak).expect("third selection");
        assert_eq!(streak, USER_PRIORITY_STREAK_CAP);
        assert!(matches!(queue.remove(idx), Some(Queued::TaskAnswer { prompt, .. }) if prompt == "ans"));

        // 4) Even with another User waiting, hitting USER_PRIORITY_STREAK_CAP yields 1 turn to background and resets streak.
        queue.push_back(Queued::User { lane: main.clone(), entry_id: "e4".into(), text: "u4".into() });
        let idx = select_next_index(&queue, &mut streak).expect("anti-starvation yield");
        assert_eq!(idx, 0);
        assert_eq!(streak, 0);
        assert!(matches!(queue.remove(idx), Some(Queued::Routine(id)) if id == "r1"));

        // 5) Streak reset allows the waiting User to preempt FollowUp again.
        let idx = select_next_index(&queue, &mut streak).expect("user resumes priority");
        assert_eq!(streak, 1);
        assert!(matches!(queue.remove(idx), Some(Queued::User { text, .. }) if text == "u4"));

        // `take_matching_replies` coalesces same-Access replies while isolating different Access levels.
        let mut reply_queue = std::collections::VecDeque::from([
            Queued::BotReply(crate::chat::team::BotReply::for_test("1", "b", "allow-1", 0, Access::Allow)),
            Queued::BotReply(crate::chat::team::BotReply::for_test("2", "c", "ask-1", 0, Access::Ask)),
            Queued::BotReply(crate::chat::team::BotReply::for_test("3", "d", "allow-2", 0, Access::Allow)),
        ]);
        let first_batch = take_matching_replies(&mut reply_queue, 0);
        assert_eq!(first_batch.len(), 2);
        assert!(first_batch.iter().all(|r| r.access() == Access::Allow));
        assert_eq!(reply_queue.len(), 1);
        let second_batch = take_matching_replies(&mut reply_queue, 0);
        assert_eq!(second_batch.len(), 1);
        assert_eq!(second_batch[0].access(), Access::Ask);
    }
}
