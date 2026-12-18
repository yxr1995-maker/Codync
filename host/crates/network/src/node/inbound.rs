//! What this computer answers: joins, hellos and letters for its agents.

use super::{Inner, check_name, locked, remember};
use crate::guard::digest;
use crate::reach::Reach;
use crate::remote_share::{
    MAX_CONCURRENT_REMOTE_SHARE_PER_PEER, MAX_REMOTE_SHARE_PAYLOAD, REMOTE_SHARE_ACQUIRE_TIMEOUT,
    REMOTE_SHARE_OP_TIMEOUT, RemoteShareErrorCode, RemoteShareRequest, RemoteShareRequestContext, RemoteShareResponse,
};
use crate::roster::Change;
use crate::rules::{self, Access};
use crate::types::Message;
use crate::wire::{self, Envelope, Request, Response};
use crate::workspace::{
    MAX_CONCURRENT_OPS_PER_PEER, WORKSPACE_OP_TIMEOUT, WorkspaceErrorCode, WorkspaceRequest, WorkspaceRequestContext,
    WorkspaceResponse,
};
use anyhow::{Result, anyhow, bail};
use iroh::EndpointId;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// Letters remembered as taken, for spotting a sender's retry.
const TAKEN_MAX: usize = 1000;

#[derive(Debug)]
pub(super) struct Handler(pub(super) Arc<Inner>);

impl fmt::Debug for Inner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inner").field("me", &self.me().fmt_short().to_string()).finish_non_exhaustive()
    }
}

impl ProtocolHandler for Handler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        self.0.accepted(&conn);
        take_requests(Arc::downgrade(&self.0), conn).await;
        Ok(())
    }
}

/// Answers every request that comes on `conn`, whichever side opened it, until it closes.
pub(super) async fn take_requests(inner: Weak<Inner>, conn: Connection) {
    let peer = conn.remote_id();
    while let Ok((send, recv)) = conn.accept_bi().await {
        // A node dropped without a shutdown answers nothing more.
        let Some(inner) = inner.upgrade() else { return };
        inner.adopt(&conn);
        inner.touch_conn(&conn);
        tokio::spawn(async move {
            if let Err(e) = serve(&inner, peer, send, recv).await {
                tracing::debug!(peer = %peer.fmt_short(), error = format!("{e:#}"), "request failed");
            }
        });
    }
    if let Some(inner) = inner.upgrade() {
        let reason = conn.close_reason().map_or_else(|| "closed".to_owned(), |r| format!("{r}"));
        tracing::info!(
            peer = %peer.fmt_short(),
            name = %inner.peer_label(peer),
            reason = %reason,
            "p2p connection closed"
        );
    }
}

async fn serve(inner: &Arc<Inner>, peer: EndpointId, mut send: SendStream, mut recv: RecvStream) -> Result<()> {
    let bytes = wire::read_raw(&mut recv).await?;
    let response = match serde_json::from_slice::<Request>(&bytes) {
        Ok(request) => inner.answer(peer, request).await,
        Err(_) => inner.answer_unknown_frame(peer, &bytes),
    };
    wire::answer(&mut send, &response).await
}

fn refuse(reason: impl Into<String>) -> Response {
    Response::Refused { reason: reason.into() }
}

impl Inner {
    fn answer_unknown_frame(&self, peer: EndpointId, bytes: &[u8]) -> Response {
        let Ok(roster) = self.roster() else { return refuse("this computer isn't in a network") };
        if roster.is_removed(&peer) {
            return refuse("this computer was removed from the network");
        }
        if !roster.is_member(&peer) {
            return refuse("not a member of this network");
        }
        if let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(bytes)
            && let Some(ty) = map.get("type").and_then(serde_json::Value::as_str)
            && !ty.is_empty()
            && ty.len() <= 64
        {
            return refuse(format!("unsupported request type '{ty}'"));
        }
        refuse("unreadable request frame")
    }

    async fn answer(self: &Arc<Self>, peer: EndpointId, request: Request) -> Response {
        if let Request::Join { network, secret, name } = request {
            return self.admit(peer, &network, &secret, &name).unwrap_or_else(|e| refuse(format!("{e:#}")));
        }
        let Ok(roster) = self.roster() else { return refuse("this computer isn't in a network") };
        if roster.is_removed(&peer) {
            return refuse("this computer was removed from the network");
        }
        if !roster.is_member(&peer) {
            return refuse("not a member of this network");
        }
        // It answers, so letters that waited for it can go.
        self.clone().flush(peer);
        match request {
            Request::Hello { roster: theirs, agents, senders, client, managers } => {
                if let Err(e) = self.merge(&theirs) {
                    tracing::warn!(error = format!("{e:#}"), "couldn't save the roster");
                }
                self.saw(peer, Some(super::directory::SeenOffer { agents, senders, client, managers }));
                let local = self.local_hello();
                Response::Hello {
                    roster: self.roster().unwrap_or(roster),
                    agents: local.agents,
                    senders: local.senders,
                    client: local.client,
                    managers: local.managers,
                }
            }
            Request::Deliver { envelope } => self.take(peer, envelope).await,
            Request::Manage { caller, from_agent, payload } => {
                self.handle_manage(peer, &roster, caller, from_agent, payload).await
            }
            Request::WorkspaceOp { caller_agent, group_id, op } => {
                let peer_name = roster.name(&peer);
                self.handle_workspace_op(peer, peer_name, caller_agent, group_id, op).await
            }
            Request::ProfileSync { payload } => self.handle_profile_sync(peer, &roster, payload).await,
            Request::RemoteShare { caller_agent, op } => {
                let peer_name = roster.name(&peer);
                self.handle_remote_share(peer, peer_name, caller_agent, op).await
            }
            Request::Join { .. } => unreachable!("handled above"),
        }
    }

    async fn handle_manage(
        self: &Arc<Self>,
        peer: EndpointId,
        roster: &crate::roster::Roster,
        caller: wire::ManageCaller,
        from_agent: String,
        payload: serde_json::Value,
    ) -> Response {
        if !self.ready.load(Ordering::Acquire) {
            return refuse("this computer is still starting");
        }
        let from_agent = from_agent.trim().to_owned();
        if from_agent.is_empty() || from_agent.len() > wire::MAX_ADDRESS || from_agent.contains(char::is_whitespace) {
            return refuse("invalid sender agent");
        }
        let peer_name = roster.name(&peer);
        let can_manage = match self.verify_manage_sender(peer, &peer_name, caller, &from_agent) {
            Ok((true, _, can_manage)) => can_manage,
            Ok((false, _, _)) => {
                return refuse(format!("unverified sender {from_agent}@{peer_name}"));
            }
            Err(reason) => return refuse(reason),
        };
        let access = if peer == self.me() {
            Access::Allow
        } else {
            let default = *locked(&self.default_access);
            rules::access(&locked(&self.rules), default, &peer_name, &from_agent, "*")
        };
        if access == Access::Deny {
            return refuse(format!("this computer doesn't accept manage requests from {from_agent}@{peer_name}"));
        }
        let Some(handler) = locked(&self.manage_handler).clone() else {
            return refuse("this computer does not support cross-computer team management");
        };
        let req = super::ManageRequest { peer, computer: peer_name, caller, from_agent, can_manage, access, payload };
        match handler(req).await {
            Ok(payload) => Response::Manage { payload },
            Err(reason) => refuse(reason),
        }
    }

    async fn handle_profile_sync(
        self: &Arc<Self>,
        peer: EndpointId,
        roster: &crate::roster::Roster,
        payload: serde_json::Value,
    ) -> Response {
        if let Err(e) = wire::check_profile_sync_payload(&payload) {
            return refuse(format!("{e:#}"));
        }
        let peer_name = roster.name(&peer);
        let access = if peer == self.me() {
            Access::Allow
        } else {
            let default = *locked(&self.default_access);
            rules::access(&locked(&self.rules), default, &peer_name, "codync-desktop", "*")
        };
        if access == Access::Deny {
            return refuse(format!("this computer doesn't accept profile sync requests from {peer_name}"));
        }
        let Some(handler) = locked(&self.profile_sync_handler).clone() else {
            return refuse("this computer does not support login profile sync");
        };
        let req = super::ProfileSyncRequest { peer, computer: peer_name, payload };
        match handler(req).await {
            Ok(payload) => Response::ProfileSync { payload },
            Err(reason) => refuse(reason),
        }
    }

    async fn handle_workspace_op(
        self: &Arc<Self>,
        peer: EndpointId,
        peer_name: String,
        caller_agent: String,
        group_id: String,
        op: WorkspaceRequest,
    ) -> Response {
        self.handle_workspace_op_with_timeouts(
            peer,
            peer_name,
            caller_agent,
            group_id,
            op,
            Duration::from_secs(5),
            WORKSPACE_OP_TIMEOUT,
        )
        .await
    }

    #[expect(clippy::too_many_arguments, reason = "timeout knobs keep unit tests deterministic")]
    async fn handle_workspace_op_with_timeouts(
        self: &Arc<Self>,
        peer: EndpointId,
        peer_name: String,
        caller_agent: String,
        group_id: String,
        op: WorkspaceRequest,
        acquire_timeout: Duration,
        op_timeout: Duration,
    ) -> Response {
        if let Err(e) = wire::check_workspace_op(&caller_agent, &group_id, &op) {
            return Response::Workspace(WorkspaceResponse::err(WorkspaceErrorCode::InvalidRequest, e.to_string()));
        }
        // Guard 1: verified peer must currently advertise `caller_agent`.
        if !self.offers_agent(&peer, &caller_agent) {
            return Response::Workspace(WorkspaceResponse::err(
                WorkspaceErrorCode::UnknownCallerAgent,
                format!("agent {caller_agent} is not offered by {peer_name}"),
            ));
        }
        let sem = {
            let mut map = locked(&self.workspace_semaphores);
            map.entry(peer).or_insert_with(|| Arc::new(Semaphore::new(MAX_CONCURRENT_OPS_PER_PEER))).clone()
        };
        let Ok(Ok(permit)) = tokio::time::timeout(acquire_timeout, sem.acquire_owned()).await else {
            return Response::Workspace(WorkspaceResponse::err(
                WorkspaceErrorCode::Busy,
                "too many concurrent workspace requests from peer",
            ));
        };
        let Some(handler) = locked(&self.workspace_handler).clone() else {
            return Response::Workspace(WorkspaceResponse::err(
                WorkspaceErrorCode::WorkspaceNotBound,
                "workspace handler is not registered on this node",
            ));
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let ctx = WorkspaceRequestContext {
            peer_id: peer,
            peer_name,
            caller_agent,
            group_id,
            op,
            cancelled: cancelled.clone(),
        };
        // Own the semaphore permit inside the spawned worker so a timeout never releases the slot before a slow
        // blocking task has actually observed `cancelled` and returned.
        let worker = tokio::spawn(async move {
            let _permit = permit;
            handler.handle(ctx).await
        });
        match tokio::time::timeout(op_timeout, worker).await {
            Ok(Ok(resp)) => Response::Workspace(resp),
            Ok(Err(err)) => Response::Workspace(WorkspaceResponse::err(
                WorkspaceErrorCode::Internal,
                format!("workspace worker failed: {err}"),
            )),
            Err(_) => {
                cancelled.store(true, Ordering::Relaxed);
                Response::Workspace(WorkspaceResponse::err(
                    WorkspaceErrorCode::Timeout,
                    "workspace operation timed out",
                ))
            }
        }
    }

    async fn handle_remote_share(
        self: &Arc<Self>,
        peer: EndpointId,
        peer_name: String,
        caller_agent: String,
        op: RemoteShareRequest,
    ) -> Response {
        self.handle_remote_share_with_timeouts(
            peer,
            peer_name,
            caller_agent,
            op,
            REMOTE_SHARE_ACQUIRE_TIMEOUT,
            REMOTE_SHARE_OP_TIMEOUT,
        )
        .await
    }

    async fn handle_remote_share_with_timeouts(
        self: &Arc<Self>,
        peer: EndpointId,
        peer_name: String,
        caller_agent: String,
        op: RemoteShareRequest,
        acquire_timeout: Duration,
        op_timeout: Duration,
    ) -> Response {
        if let Err((code, msg)) = wire::check_remote_share(&caller_agent, &op) {
            return Response::RemoteShare(RemoteShareResponse::err(code, msg));
        }
        if !self.verify_remote_share_sender(peer, &caller_agent) {
            return Response::RemoteShare(RemoteShareResponse::err(
                RemoteShareErrorCode::UnauthorizedPeer,
                format!("unverified sender {caller_agent}@{peer_name}"),
            ));
        }
        let access = if peer == self.me() {
            Access::Allow
        } else {
            let default = *locked(&self.default_access);
            rules::access(&locked(&self.rules), default, &peer_name, &caller_agent, "*")
        };
        if access == Access::Deny {
            return Response::RemoteShare(RemoteShareResponse::err(
                RemoteShareErrorCode::AccessDenied,
                format!("this computer doesn't accept remote share requests from {caller_agent}@{peer_name}"),
            ));
        }
        let Some(handler) = locked(&self.remote_share_handler).clone() else {
            return refuse("this computer does not support remote MCP/skill sharing");
        };
        let sem = {
            let mut map = locked(&self.remote_share_semaphores);
            map.entry(peer).or_insert_with(|| Arc::new(Semaphore::new(MAX_CONCURRENT_REMOTE_SHARE_PER_PEER))).clone()
        };
        let Ok(Ok(permit)) = tokio::time::timeout(acquire_timeout, sem.acquire_owned()).await else {
            return Response::RemoteShare(RemoteShareResponse::err(
                RemoteShareErrorCode::Busy,
                "too many concurrent remote share requests from peer",
            ));
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let ctx = RemoteShareRequestContext {
            peer_id: peer,
            peer_name,
            caller_agent,
            access,
            op,
            cancelled: cancelled.clone(),
        };
        let worker = tokio::spawn(async move {
            let _permit = permit;
            handler.handle(ctx).await
        });
        let resp = match tokio::time::timeout(op_timeout, worker).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                RemoteShareResponse::err(RemoteShareErrorCode::Internal, format!("remote share worker failed: {err}"))
            }
            Err(_) => {
                cancelled.store(true, Ordering::Relaxed);
                RemoteShareResponse::err(RemoteShareErrorCode::Timeout, "remote share operation timed out")
            }
        };
        if serde_json::to_vec(&resp).map_or(usize::MAX, |v| v.len()) > MAX_REMOTE_SHARE_PAYLOAD {
            return Response::RemoteShare(RemoteShareResponse::err(
                RemoteShareErrorCode::PayloadTooLarge,
                "remote share response exceeds payload limit",
            ));
        }
        Response::RemoteShare(resp)
    }

    /// A letter for one of this computer's agents: checked, then handed to the app or knocked
    /// into the agent's harness.
    pub(super) async fn take(self: &Arc<Self>, peer: EndpointId, envelope: Envelope) -> Response {
        if let Err(e) = wire::check(&envelope) {
            return refuse(e.to_string());
        }
        if !self.ready.load(Ordering::Acquire) {
            return Response::Later { reason: "this computer is still starting".into() };
        }
        let key = format!("{peer}:{}", envelope.id);
        if locked(&self.taken).contains(&key) {
            // The sender didn't hear back the first time; it was already delivered.
            return Response::Stored;
        }
        // Without a network, only this computer's own agents write here.
        let roster = locked(&self.roster).clone();
        let name = |id: &EndpointId| roster.as_ref().map_or_else(|| "local".into(), |r| r.name(id));
        // This computer's rules, for letters from the others that don't answer one of its own.
        let answers = self.answers(peer, &envelope);
        let known = locked(&self.identity).agents.iter().find(|(a, _)| a.id == envelope.to).map(|(_, r)| r.clone());
        let access = if peer == self.me() {
            Access::Allow
        } else if matches!(known, Some(Reach::Mailbox { .. })) && !answers {
            // A session's mailbox is open only to the senders a rule names it for.
            rules::mailbox_access(&locked(&self.rules), &name(&peer), &envelope.from, &envelope.to)
        } else {
            let default = *locked(&self.default_access);
            rules::access(&locked(&self.rules), default, &name(&peer), &envelope.from, &envelope.to)
        };
        let access = match access {
            Access::Deny if !answers => {
                return refuse(format!("{} doesn't take messages from {}@{}", envelope.to, envelope.from, name(&peer)));
            }
            // An answer this computer asked for comes in whatever the rules say now, never freer than `ask`.
            Access::Deny => Access::Ask,
            access => access,
        };
        let reach = match known {
            Some(reach) => reach,
            // An answer to an agent that has since been renamed, gone or kept off the network: the
            // app knows its request by id and still takes it. Only a real answer: one this
            // computer asked for.
            None if envelope.reply_to.is_some() && answers => Reach::App,
            None => return refuse(format!("{} has no agent called {}", name(&self.me()), envelope.to)),
        };
        // Only the app can hold an agent to a ceiling: a session the network knocks on acts as it likes.
        // An answer too: it is text from that computer like a request. An answer the app keeps for a
        // session that asked (its mailbox) is only read, like an answer to the app's own agents.
        let held_by_app = reach == Reach::App || (answers && reach.by_app());
        if access.is_ceiling() && !held_by_app {
            return refuse(format!(
                "{} can't be held to asking its user, so it doesn't take messages from {}@{}",
                envelope.to,
                envelope.from,
                name(&peer)
            ));
        }
        let pair = format!("{peer}/{}>{}", envelope.from, envelope.to);
        let meta = envelope.meta.as_ref().map(ToString::to_string).unwrap_or_default();
        // Two answers to two different letters may well say the same thing ("Done.").
        let said = digest(&[&envelope.body, &meta, envelope.reply_to.as_deref().unwrap_or_default()]);
        let is_heartbeat = answers && !envelope.wake && crate::types::is_stage_heartbeat_meta(envelope.meta.as_ref());
        let admitted = if is_heartbeat {
            locked(&self.guard).admit_heartbeat(pair.clone(), envelope.hops, said, Instant::now())
        } else {
            locked(&self.guard).admit(pair.clone(), envelope.hops, said, Instant::now())
        };
        if let Err(reason) = admitted {
            return refuse(reason);
        }
        // An answer that says how the request ended (`meta`) is the last one past the rules;
        // non-terminal stage heartbeats keep the request open until the terminal receipt arrives.
        let ended = envelope.reply_to.clone().filter(|_| answers && envelope.meta.is_some() && !is_heartbeat);
        // A recipient can reply as soon as delivery wakes it, before the handoff returns.
        // Keep this bounded metadata even on failure: a harness may already have seen the letter.
        self.heard(&envelope.id, envelope.hops);
        let handed_over = self.hand_over(&reach, envelope.open(name(&peer), access)).await;
        match handed_over {
            Ok(()) => {
                remember(&mut locked(&self.taken), key, TAKEN_MAX);
                if let Some(request) = ended {
                    locked(&self.asked).retain(|(sent, to, _)| *sent != request || *to != peer);
                }
                Response::Stored
            }
            Err(e) => {
                // Not delivered, so the same words may come again.
                if is_heartbeat {
                    locked(&self.guard).forget_heartbeat(&pair);
                } else {
                    locked(&self.guard).forget(&pair);
                }
                refuse(format!("{e:#}"))
            }
        }
    }

    async fn hand_over(&self, reach: &Reach, message: Message) -> Result<()> {
        if reach.by_app() {
            return self.inbox.try_send(message).map_err(|_| anyhow!("too many unread messages; try again later"));
        }
        if !message.wake {
            locked(&self.held).keep(message);
            return Ok(());
        }
        let batch = locked(&self.held).with(message);
        let reply_command = locked(&self.reply_command).clone();
        let knocked = reach.knock(&batch, &reply_command).await;
        if knocked.is_err() {
            locked(&self.held).put_back(batch);
        }
        knocked
    }

    fn admit(self: &Arc<Self>, peer: EndpointId, network: &EndpointId, secret: &str, name: &str) -> Result<Response> {
        let mut guard = locked(&self.roster);
        let roster = guard.as_mut().ok_or_else(|| anyhow!("this computer isn't in a network"))?;
        if roster.network != *network {
            bail!("this invite is for another network");
        }
        if roster.is_removed(&peer) {
            bail!("this computer was removed from the network; reset its key to join again");
        }
        let name = roster.free_name(&check_name(name)?, &peer);
        // Single use: taken only once everything else checks out.
        let valid = locked(&self.invites).remove(secret).is_some_and(|until| until > Instant::now());
        if !valid {
            bail!("this invite expired or was already used");
        }
        let key = self.endpoint.secret_key();
        roster
            .sign(key, wire::now_ms(), Change::Admit { id: peer, name })
            .map_err(|_| anyhow!("this computer can no longer invite: only the owner and admins can"))?;
        let welcome = Response::Welcome { roster: roster.clone() };
        self.save(roster)?;
        drop(guard);
        self.saw(peer, Some(super::directory::SeenOffer::default()));
        tracing::info!(peer = %peer.fmt_short(), "a computer joined the network");
        self.clone().hello_all();
        Ok(welcome)
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::agent;
    use super::*;
    use crate::node::Node;
    use crate::types::{Connector, Letter, Sent};
    use std::sync::Mutex;
    use std::task::{Context, Wake, Waker};

    struct ObserveHops {
        inner: Arc<Inner>,
        letter: String,
        observed: Mutex<Option<u8>>,
    }

    impl Wake for ObserveHops {
        fn wake(self: Arc<Self>) {
            *locked(&self.observed) = self.inner.hops_of(&self.letter);
        }
    }

    #[tokio::test]
    async fn reply_hops_are_available_when_delivery_wakes_the_recipient() {
        let dir = std::env::temp_dir().join(format!("codync-network-hops-{}", wire::random_hex(8)));
        let started = Node::start(&dir, &Connector::Private).await;
        let (node, mut inbox) = started.expect("start an isolated node");
        node.set_agents(["sender", "recipient"].map(agent));
        let recipient = node.resolve("recipient").expect("local recipient");
        let letter = Letter::new("sender", recipient, "reply immediately").hops(3);
        let observer =
            Arc::new(ObserveHops { inner: node.inner.clone(), letter: letter.id.clone(), observed: Mutex::new(None) });
        let waker = Waker::from(observer.clone());
        let mut context = Context::from_waker(&waker);
        assert!(inbox.poll_recv(&mut context).is_pending());

        let sent = node.send(letter).await;
        assert_eq!(sent.expect("deliver locally"), Sent::Delivered);
        let delivered_hops = *locked(&observer.observed);
        node.shutdown().await;
        std::fs::remove_dir_all(dir).expect("remove isolated state");
        assert_eq!(delivered_hops, Some(3), "an immediately woken reader must retain the reply chain");
    }

    #[tokio::test]
    async fn a_mailbox_takes_letters_only_where_a_rule_allows_them() {
        use crate::rules::Rule;
        use crate::wire::{Agent, AgentKind};
        let root = std::env::temp_dir().join(format!("codync-network-mailbox-{}", wire::random_hex(8)));
        let (desk, mut inbox) = Node::start(&root.join("desk"), &Connector::Private).await.expect("start desk");
        desk.create("desk").expect("create");
        // A host's default: letters come in under a ceiling, which a session can't be held to.
        desk.set_default_access(Access::Auto);
        let session = Agent {
            id: "api-claude".into(),
            name: "Fix login".into(),
            about: String::new(),
            kind: AgentKind::ClaudeCode,
        };
        desk.set_agents([(session, Reach::Mailbox { session: "claude-code:s1".into() })]);
        let (laptop, _) = Node::start(&root.join("laptop"), &Connector::Private).await.expect("start laptop");
        laptop.set_agents([agent("lead")]);
        laptop.join(&desk.invite().expect("invite"), "laptop").await.expect("join");
        laptop.peers().await.expect("hear desk");
        let to = laptop.resolve("api-claude@desk").expect("offered");
        let refused = laptop.send(Letter::new("lead", to.clone(), "hi")).await.expect_err("under a ceiling");
        // No rule names it: the default (a ceiling, or anything else) never opens a mailbox.
        assert!(format!("{refused:#}").contains("doesn't take messages"), "{refused:#}");
        desk.set_rules(vec![Rule::new(Access::Allow, "lead@laptop", "api-claude").expect("a rule")]).expect("rules");
        assert_eq!(laptop.send(Letter::new("lead", to, "hi again")).await.expect("allowed"), Sent::Delivered);
        let taken = inbox.recv().await.expect("the app takes it");
        assert_eq!((taken.to.as_str(), taken.body.as_str()), ("api-claude", "hi again"));
        for node in [&desk, &laptop] {
            node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_mailbox_takes_the_answer_to_its_own_request_under_a_ceiling() {
        use crate::wire::{Agent, AgentKind};
        let root = std::env::temp_dir().join(format!("codync-network-answer-{}", wire::random_hex(8)));
        let (desk, mut inbox) = Node::start(&root.join("desk"), &Connector::Private).await.expect("start desk");
        desk.create("desk").expect("create");
        desk.set_default_access(Access::Auto);
        let session = Agent {
            id: "api-claude".into(),
            name: "api-claude".into(),
            about: String::new(),
            kind: AgentKind::ClaudeCode,
        };
        desk.set_agents([(session, Reach::Mailbox { session: "claude-code:s1".into() })]);
        let (laptop, mut laptop_inbox) =
            Node::start(&root.join("laptop"), &Connector::Private).await.expect("start laptop");
        laptop.set_agents([agent("lead")]);
        laptop.join(&desk.invite().expect("invite"), "laptop").await.expect("join");
        laptop.peers().await.expect("hear desk");
        desk.peers().await.expect("hear laptop");
        let lead = desk.resolve("lead@laptop").expect("offered");
        let question = Letter::new("api-claude", lead, "status?");
        let id = question.id.clone();
        assert_eq!(desk.send(question).await.expect("asked"), Sent::Delivered);
        laptop_inbox.recv().await.expect("the lead's app takes it");
        let to = laptop.resolve("api-claude@desk").expect("offered");
        let answer = Letter::new("lead", to, "all green").reply_to(id);
        assert_eq!(laptop.send(answer).await.expect("an answer it asked for"), Sent::Delivered);
        assert_eq!(inbox.recv().await.expect("kept for the session").body, "all green");
        for node in [&desk, &laptop] {
            node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn manage_rpc_checks_rules_and_fails_fast_when_offline_or_unknown() {
        use crate::rules::Rule;
        use serde_json::json;
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!("codync-network-manage-{}", wire::random_hex(8)));
        let (desk, _) = Node::start(&root.join("desk"), &Connector::Private).await.expect("start desk");
        desk.create("desk").expect("create");
        desk.set_default_access(Access::Auto);
        desk.set_agents([agent("lead")]);

        let (laptop, _) = Node::start(&root.join("laptop"), &Connector::Private).await.expect("start laptop");
        laptop.set_agents([agent("lead")]);
        laptop.set_manage_handler(|req| async move {
            Ok(json!({"from": req.from_agent, "computer": req.computer, "access": req.access, "echo": req.payload}))
        });
        laptop.join(&desk.invite().expect("invite"), "laptop").await.expect("join");
        desk.peers().await.expect("hear laptop");

        let reply = desk
            .manage_call("laptop", "lead", json!({"op": "ping"}), Duration::from_secs(10))
            .await
            .expect("online manage RPC");
        assert_eq!(reply["from"], "lead");
        assert_eq!(reply["computer"], "desk");
        assert_eq!(reply["echo"]["op"], "ping");

        // Unknown host fails fast without queueing.
        let unknown = desk
            .manage_call("ghost", "lead", json!({"op": "ping"}), Duration::from_secs(5))
            .await
            .expect_err("unknown host");
        assert!(unknown.to_string().contains("unknown target host"), "{unknown}");

        // Access::Deny refuses immediately.
        laptop.set_rules(vec![Rule::new(Access::Deny, "lead@desk", "*").expect("deny rule")]).expect("rules");
        let denied = desk
            .manage_call("laptop", "lead", json!({"op": "ping"}), Duration::from_secs(5))
            .await
            .expect_err("denied");
        assert!(denied.to_string().contains("doesn't accept manage requests"), "{denied}");

        // Offline peer fails cleanly without queueing.
        laptop.shutdown().await;
        let _ = desk.peers().await;
        let offline = desk
            .manage_call("laptop", "lead", json!({"op": "ping"}), Duration::from_secs(5))
            .await
            .expect_err("offline host");
        assert!(offline.to_string().contains("offline"), "{offline}");

        desk.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    async fn assert_raw_manage_refused(
        desk: &Node,
        target: EndpointId,
        caller: wire::ManageCaller,
        from_agent: &str,
        expected: &str,
    ) {
        let resp = desk
            .inner
            .call(
                target,
                &Request::Manage {
                    caller,
                    from_agent: from_agent.into(),
                    payload: serde_json::json!({"op": "list_team"}),
                },
            )
            .await
            .expect("wire call returns refused");
        match resp {
            Response::Refused { reason } => assert!(reason.contains(expected), "expected {expected:?} in {reason}"),
            _ => panic!("expected Refused containing {expected:?}"),
        }
    }

    #[tokio::test]
    async fn manage_rpc_rejects_unowned_and_spoofed_senders_over_quic() {
        use crate::rules::Rule;
        use crate::wire::ManageCaller;
        use serde_json::json;
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!("codync-network-manage-spoof-{}", wire::random_hex(8)));
        let (desk, _) = Node::start(&root.join("desk"), &Connector::Private).await.expect("start desk");
        desk.create("desk").expect("create");
        desk.set_agents([agent("lead"), agent("worker")]);
        desk.set_senders(["unoffered-bot".to_owned()]);
        desk.set_client_sender(Some("codync-desktop"));
        desk.set_managers(["lead".to_owned()]);

        let (laptop, _) = Node::start(&root.join("laptop"), &Connector::Private).await.expect("start laptop");
        laptop.set_default_access(Access::Auto);
        laptop.set_agents([agent("lead")]);
        laptop.set_manage_handler(|req| async move { Ok(json!({"from": req.from_agent})) });
        laptop.join(&desk.invite().expect("invite"), "laptop").await.expect("join");
        let peers_on_laptop = laptop.peers().await.expect("hear desk");
        desk.peers().await.expect("hear laptop");

        let desk_peer = peers_on_laptop.iter().find(|p| p.name == "desk").expect("desk peer");
        let offered_ids: Vec<&str> = desk_peer.agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(offered_ids, vec!["lead", "worker"]);

        for (from, needle) in [
            ("forged", "isn't one of this computer's agents"),
            ("codync-desktop", "reserved for client requests"),
            ("worker", "not authorized to manage"),
        ] {
            let err = desk
                .manage_call("laptop", from, json!({"op": "list_team"}), Duration::from_secs(5))
                .await
                .expect_err("sender-side reject");
            assert!(err.to_string().contains(needle), "{from}: {err}");
        }

        laptop.set_rules(vec![Rule::new(Access::Allow, "*@desk", "*").expect("allow all desk")]).expect("rules");
        assert_raw_manage_refused(&desk, laptop.id(), ManageCaller::Agent, "forged", "unverified sender forged@desk")
            .await;
        assert_raw_manage_refused(
            &desk,
            laptop.id(),
            ManageCaller::Agent,
            "codync-desktop",
            "reserved for client requests",
        )
        .await;
        assert_raw_manage_refused(&desk, laptop.id(), ManageCaller::Client, "lead", "unverified sender lead@desk")
            .await;
        assert_raw_manage_refused(&desk, laptop.id(), ManageCaller::Agent, "worker", "not an authorized team manager")
            .await;

        for node in [&desk, &laptop] {
            node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn manage_rpc_enforces_client_isolation_and_manager_sync_over_quic() {
        use crate::rules::Rule;
        use serde_json::json;
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!("codync-network-manage-iso-{}", wire::random_hex(8)));
        let (desk, _) = Node::start(&root.join("desk"), &Connector::Private).await.expect("start desk");
        desk.create("desk").expect("create");
        desk.set_agents([agent("lead"), agent("worker")]);
        desk.set_senders(["unoffered-bot".to_owned()]);
        desk.set_client_sender(Some("codync-desktop"));
        desk.set_managers(["lead".to_owned()]);

        let (laptop, _) = Node::start(&root.join("laptop"), &Connector::Private).await.expect("start laptop");
        laptop.set_default_access(Access::Auto);
        laptop.set_agents([agent("lead")]);
        laptop.set_manage_handler(|req| async move {
            Ok(json!({
                "caller": req.caller,
                "from": req.from_agent,
                "can_manage": req.can_manage,
                "computer": req.computer,
            }))
        });
        laptop.join(&desk.invite().expect("invite"), "laptop").await.expect("join");
        laptop.peers().await.expect("hear desk");
        desk.peers().await.expect("hear laptop");

        laptop
            .set_rules(vec![
                Rule::new(Access::Allow, "lead@desk", "*").expect("allow lead"),
                Rule::new(Access::Deny, "*@desk", "*").expect("deny rest"),
            ])
            .expect("rules");
        let client_denied = desk
            .manage_call_client("laptop", json!({"op": "create_bot"}), Duration::from_secs(5))
            .await
            .expect_err("client must not inherit lead@desk allow rule");
        assert!(client_denied.to_string().contains("doesn't accept manage requests"), "{client_denied}");

        laptop
            .set_rules(vec![
                Rule::new(Access::Allow, "codync-desktop@desk", "*").expect("allow client"),
                Rule::new(Access::Allow, "lead@desk", "*").expect("allow lead"),
                Rule::new(Access::Deny, "*@desk", "*").expect("deny rest"),
            ])
            .expect("rules");
        let client_ok = desk
            .manage_call_client("laptop", json!({"op": "create_bot"}), Duration::from_secs(5))
            .await
            .expect("client allowed when explicitly permitted");
        assert_eq!(
            (&client_ok["caller"], &client_ok["from"], &client_ok["can_manage"]),
            (&json!("client"), &json!("codync-desktop"), &json!(false))
        );

        let lead_ok = desk
            .manage_call("laptop", "lead", json!({"op": "list_team"}), Duration::from_secs(5))
            .await
            .expect("lead allowed");
        assert_eq!(
            (&lead_ok["caller"], &lead_ok["from"], &lead_ok["can_manage"]),
            (&json!("agent"), &json!("lead"), &json!(true))
        );

        laptop.set_rules(vec![Rule::new(Access::Allow, "*@desk", "*").expect("allow all desk")]).expect("rules");
        desk.set_managers(["lead".to_owned(), "unoffered-bot".to_owned()]);
        let unoffered_ok = desk
            .manage_call("laptop", "unoffered-bot", json!({"op": "list_team"}), Duration::from_secs(5))
            .await
            .expect("unoffered manager syncs via hello");
        assert_eq!((&unoffered_ok["from"], &unoffered_ok["can_manage"]), (&json!("unoffered-bot"), &json!(true)));

        for node in [&desk, &laptop] {
            node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(root);
    }

    struct BlockingWorkspaceHandler {
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        saw_cancelled: Arc<AtomicBool>,
    }

    impl crate::workspace::WorkspaceHandler for BlockingWorkspaceHandler {
        fn handle<'a>(
            &'a self,
            ctx: WorkspaceRequestContext,
        ) -> std::pin::Pin<Box<dyn Future<Output = WorkspaceResponse> + Send + 'a>> {
            Box::pin(async move {
                let started = self.started.clone();
                let release = self.release.clone();
                let saw_cancelled = self.saw_cancelled.clone();
                tokio::task::spawn_blocking(move || {
                    started.notify_one();
                    while !ctx.is_cancelled() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    saw_cancelled.store(true, Ordering::Relaxed);
                    let handle = tokio::runtime::Handle::current();
                    handle.block_on(release.notified());
                    WorkspaceResponse::Ok(crate::workspace::WorkspacePayload::Mkdir { created: false })
                })
                .await
                .unwrap()
            })
        }
    }

    #[tokio::test]
    async fn workspace_op_timeout_signals_cancellation_and_holds_permit_until_worker_exits() {
        use tokio::sync::Notify;

        let root = std::env::temp_dir().join(format!("codync-network-ws-timeout-{}", wire::random_hex(8)));
        let (desk, _) = Node::start(&root.join("desk"), &Connector::Private).await.expect("start desk");
        desk.create("desk").expect("create");
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let saw_cancelled = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(BlockingWorkspaceHandler {
            started: started.clone(),
            release: release.clone(),
            saw_cancelled: saw_cancelled.clone(),
        });
        desk.set_workspace_handler(handler);

        let (laptop, _) = Node::start(&root.join("laptop"), &Connector::Private).await.expect("start laptop");
        laptop.set_agents([agent("coder")]);
        laptop.join(&desk.invite().expect("invite"), "laptop").await.expect("join");
        desk.peers().await.expect("desk hears laptop");

        let peer_id = laptop.id();
        let op = WorkspaceRequest::Mkdir { rel_path: "sub".into(), create_parents: Some(false) };

        let sem = {
            let mut map = locked(&desk.inner.workspace_semaphores);
            map.entry(peer_id).or_insert_with(|| Arc::new(Semaphore::new(MAX_CONCURRENT_OPS_PER_PEER))).clone()
        };
        let held =
            sem.clone().acquire_many_owned(u32::try_from(MAX_CONCURRENT_OPS_PER_PEER - 1).unwrap()).await.unwrap();

        let resp = desk
            .inner
            .handle_workspace_op_with_timeouts(
                peer_id,
                "laptop".into(),
                "coder".into(),
                "grp-1".into(),
                op.clone(),
                Duration::from_millis(20),
                Duration::from_millis(30),
            )
            .await;
        assert!(
            matches!(resp, Response::Workspace(WorkspaceResponse::Err { code: WorkspaceErrorCode::Timeout, .. })),
            "expected Timeout response"
        );
        started.notified().await;
        tokio::time::timeout(Duration::from_secs(2), async {
            while !saw_cancelled.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("worker observed cancellation");

        // While the timed-out worker is still running, the last permit MUST still be held (next request gets Busy).
        assert_eq!(sem.available_permits(), 0);
        let busy = desk
            .inner
            .handle_workspace_op_with_timeouts(
                peer_id,
                "laptop".into(),
                "coder".into(),
                "grp-1".into(),
                op,
                Duration::from_millis(20),
                Duration::from_millis(30),
            )
            .await;
        assert!(
            matches!(busy, Response::Workspace(WorkspaceResponse::Err { code: WorkspaceErrorCode::Busy, .. })),
            "expected Busy response"
        );

        // Once the worker exits, the permit is released cleanly.
        release.notify_waiters();
        tokio::time::timeout(Duration::from_secs(2), async {
            while sem.available_permits() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("permit released after worker exited");
        drop(held);
        assert_eq!(sem.available_permits(), MAX_CONCURRENT_OPS_PER_PEER);

        for node in [&desk, &laptop] {
            node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(root);
    }

    struct EchoRemoteShareHandler {
        delay_ms: u64,
        saw_cancelled: Arc<AtomicBool>,
    }

    impl crate::remote_share::RemoteShareHandler for EchoRemoteShareHandler {
        fn handle<'a>(
            &'a self,
            ctx: RemoteShareRequestContext,
        ) -> std::pin::Pin<Box<dyn Future<Output = RemoteShareResponse> + Send + 'a>> {
            Box::pin(async move {
                if self.delay_ms > 0 {
                    let deadline = Instant::now() + Duration::from_millis(self.delay_ms);
                    while Instant::now() < deadline {
                        if ctx.is_cancelled() {
                            self.saw_cancelled.store(true, Ordering::Relaxed);
                            return RemoteShareResponse::err(RemoteShareErrorCode::Timeout, "cancelled");
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
                RemoteShareResponse::Ok(crate::remote_share::RemoteSharePayload::SharedSkills { skills: Vec::new() })
            })
        }
    }

    #[tokio::test]
    async fn remote_share_rpc_enforces_sender_rules_unsupported_and_unknown_frames_over_quic() {
        use crate::rules::Rule;

        let root = std::env::temp_dir().join(format!("codync-network-rshare-{}", wire::random_hex(8)));
        let (desk, _) = Node::start(&root.join("desk"), &Connector::Private).await.expect("start desk");
        desk.create("desk").expect("create");
        desk.set_agents([agent("lead")]);

        let (laptop, _) = Node::start(&root.join("laptop"), &Connector::Private).await.expect("start laptop");
        laptop.set_default_access(Access::Auto);
        laptop.set_agents([agent("coder")]);
        laptop.join(&desk.invite().expect("invite"), "laptop").await.expect("join");
        desk.peers().await.expect("desk hears laptop");
        laptop.peers().await.expect("laptop hears desk");

        // 1. Unknown future JSON frame returns graceful Refused without breaking subsequent requests.
        let conn = desk.inner.open(laptop.id()).expect("open conn");
        let (mut send, mut recv) = conn.open_bi().await.expect("open_bi");
        send.write_all(br#"{"type":"futureRpcV99","payload":{}}"#).await.expect("write");
        send.finish().expect("finish");
        let unknown_resp: Response = wire::read(&mut recv).await.expect("read refused");
        assert!(
            matches!(unknown_resp, Response::Refused { ref reason } if reason.contains("unsupported request type 'futureRpcV99'")),
            "expected Refused for unknown frame type"
        );

        // 2. Peer without remote_share_handler gracefully maps to Unsupported.
        let unsupported = desk
            .remote_share_op("laptop", "lead", RemoteShareRequest::ListSharedSkills, Duration::from_secs(5))
            .await
            .expect("returns RemoteShareResponse");
        assert!(
            matches!(unsupported, RemoteShareResponse::Err { code: RemoteShareErrorCode::Unsupported, .. }),
            "expected Unsupported, got {unsupported:?}"
        );

        // 3. Register handler on laptop; valid sender works, forged sender rejected, Deny rule rejected.
        let saw_cancelled = Arc::new(AtomicBool::new(false));
        laptop.set_remote_share_handler(Arc::new(EchoRemoteShareHandler {
            delay_ms: 0,
            saw_cancelled: saw_cancelled.clone(),
        }));

        let ok = desk
            .remote_share_op("laptop", "lead", RemoteShareRequest::ListSharedSkills, Duration::from_secs(5))
            .await
            .expect("ok");
        assert!(matches!(ok, RemoteShareResponse::Ok(_)), "expected Ok, got {ok:?}");

        let forged = desk
            .inner
            .call(
                laptop.id(),
                &Request::RemoteShare { caller_agent: "forged".into(), op: RemoteShareRequest::ListSharedSkills },
            )
            .await
            .expect("forged returns RemoteShare");
        assert!(matches!(
            forged,
            Response::RemoteShare(RemoteShareResponse::Err { code: RemoteShareErrorCode::UnauthorizedPeer, .. })
        ));

        laptop.set_rules(vec![Rule::new(Access::Deny, "*@desk", "*").expect("deny")]).expect("set_rules");
        let denied = desk
            .remote_share_op("laptop", "lead", RemoteShareRequest::ListSharedSkills, Duration::from_secs(5))
            .await
            .expect("denied");
        assert!(matches!(denied, RemoteShareResponse::Err { code: RemoteShareErrorCode::AccessDenied, .. }));

        // 4. Timeout signals cancellation.
        laptop.set_rules(vec![Rule::new(Access::Allow, "*@desk", "*").expect("allow")]).expect("set_rules");
        laptop.set_remote_share_handler(Arc::new(EchoRemoteShareHandler {
            delay_ms: 500,
            saw_cancelled: saw_cancelled.clone(),
        }));
        let timed_out = laptop
            .inner
            .handle_remote_share_with_timeouts(
                desk.id(),
                "desk".into(),
                "lead".into(),
                RemoteShareRequest::ListSharedSkills,
                Duration::from_millis(20),
                Duration::from_millis(30),
            )
            .await;
        assert!(matches!(
            timed_out,
            Response::RemoteShare(RemoteShareResponse::Err { code: RemoteShareErrorCode::Timeout, .. })
        ));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !saw_cancelled.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("handler observed cancellation");

        for node in [&desk, &laptop] {
            node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
