//! One computer on the network: its iroh endpoint, its roster and the agents it offers.

mod conns;
mod directory;
mod endpoint;
mod hello;
mod inbound;
mod outbox;

use crate::guard::Guard;
use crate::reach::{Held, Reach};
use crate::remote_share::{RemoteShareErrorCode, RemoteShareHandler, RemoteShareRequest, RemoteShareResponse};
use crate::roster::{self, Change, Role, Roster};
use crate::rules::{self, Rule};
use crate::types::{Address, Connector, Letter, Message, NodeOptions, Peer, Sent};
use crate::wire::{self, ALPN, Agent, Request, Response, Ticket};
use crate::workspace::{
    WorkspaceErrorCode, WorkspaceHandler, WorkspaceRequest, WorkspaceRequestContext, WorkspaceResponse,
};
use anyhow::{Context, Result, anyhow, bail};
use iroh::endpoint::Connection;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore, mpsc, watch};

/// How long an invite stays good.
pub const INVITE_FOR: Duration = Duration::from_hours(1);
const INBOX_SIZE: usize = 256;
/// Letters whose handoff count a reply may need, and requests an answer may come back to, newest kept.
const HEARD_MAX: usize = 1000;

/// Incoming cross-computer team-management RPC request handed to the host's manage handler.
pub struct ManageRequest {
    pub peer: EndpointId,
    pub computer: String,
    pub caller: wire::ManageCaller,
    pub from_agent: String,
    pub can_manage: bool,
    pub access: rules::Access,
    pub payload: Value,
}

type ManageHandler = Arc<
    dyn Fn(ManageRequest) -> Pin<Box<dyn Future<Output = std::result::Result<Value, String>> + Send>> + Send + Sync,
>;

/// Incoming cross-computer login profile sync / one-shot OAuth push RPC request.
pub struct ProfileSyncRequest {
    pub peer: EndpointId,
    pub computer: String,
    pub payload: Value,
}

type ProfileSyncHandler = Arc<
    dyn Fn(ProfileSyncRequest) -> Pin<Box<dyn Future<Output = std::result::Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

struct LocalIdentity {
    agents: Vec<(Agent, Reach)>,
    /// Names the app also sends as without offering them (`set_senders`).
    senders: Vec<String>,
    /// Reserved handle for trusted local client-initiated RPCs (`set_client_sender`).
    client_sender: Option<String>,
    /// Explicit list of handles authorized for team-management RPCs (`set_managers`), when configured.
    managers: Option<Vec<String>>,
    /// Monotonic generation bumped whenever offered agents, senders, client, or managers change.
    epoch: u64,
}

impl Default for LocalIdentity {
    fn default() -> Self {
        Self { agents: Vec::new(), senders: Vec::new(), client_sender: None, managers: None, epoch: 1 }
    }
}

struct LocalHello {
    epoch: u64,
    agents: Vec<Agent>,
    senders: Vec<String>,
    client: Option<String>,
    managers: Option<Vec<String>>,
}

pub struct Node {
    inner: Arc<Inner>,
    router: Router,
}

struct Inner {
    endpoint: Endpoint,
    dir: PathBuf,
    roster: Mutex<Option<Roster>>,
    identity: Mutex<LocalIdentity>,
    /// Latest local identity generation confirmed accepted via `Request::Hello` by each peer.
    sent_hello_gen: Mutex<HashMap<EndpointId, u64>>,
    /// The app offered its agents since the node started: until then, letters wait at the sender.
    ready: AtomicBool,
    /// The handoff count of letters taken here, by id, so a reply carries the chain on.
    heard: Mutex<VecDeque<(String, u8)>>,
    /// What each other computer offered when it last answered or wrote.
    seen: Mutex<HashMap<EndpointId, directory::Seen>>,
    invites: Mutex<HashMap<String, Instant>>,
    guard: Mutex<Guard>,
    held: Mutex<Held>,
    /// Letters already taken, so a sender's retry isn't delivered twice.
    taken: Mutex<VecDeque<String>>,
    /// Who may write to this computer's agents (`rules`).
    rules: Mutex<Vec<Rule>>,
    /// What a sender no rule matches gets ([`Node::set_default_access`]).
    default_access: Mutex<rules::Access>,
    /// Requests this computer sent, newest kept: the letter's id, the computer it went to and
    /// the agent here that sent it. That computer's answer to that agent passes the rules.
    asked: Mutex<VecDeque<(String, EndpointId, String)>>,
    outbox: Mutex<Vec<outbox::Queued>>,
    inbox: mpsc::Sender<Message>,
    /// Optional host handler for incoming `Request::Manage` RPCs.
    manage_handler: Mutex<Option<ManageHandler>>,
    /// Optional host handler for incoming `Request::ProfileSync` RPCs.
    profile_sync_handler: Mutex<Option<ProfileSyncHandler>>,
    /// Addressing overrides (`CODYNC_NETWORK_PEER_ADDRS` / `CODYNC_NETWORK_ADVERTISE_ADDRS` / saved config).
    options: NodeOptions,
    /// The open connection to each other computer, whichever side opened it ([`conns`]).
    conns: Mutex<HashMap<EndpointId, Connection>>,
    /// Last observed activity (`(conn.stable_id(), Instant)`) for each peer connection.
    conn_activity: Mutex<HashMap<EndpointId, (usize, Instant)>>,
    /// Per-peer outbox / reconnect backoff state.
    peer_backoff: Mutex<HashMap<EndpointId, outbox::BackoffState>>,
    /// Event-driven wakeup for `outbox::retry_loop`.
    retry_notify: Arc<Notify>,
    /// One connection attempt at a time per computer.
    dialing: Mutex<HashMap<EndpointId, Arc<tokio::sync::Mutex<()>>>>,
    /// Host handler for authenticated `WorkspaceOp` RPC calls.
    workspace_handler: Mutex<Option<Arc<dyn WorkspaceHandler>>>,
    /// Per-peer concurrency limiters for inbound `WorkspaceOp` calls.
    workspace_semaphores: Mutex<HashMap<EndpointId, Arc<Semaphore>>>,
    /// Host handler for authenticated `RemoteShare` RPC calls.
    remote_share_handler: Mutex<Option<Arc<dyn RemoteShareHandler>>>,
    /// Per-peer concurrency limiters for inbound `RemoteShare` calls.
    remote_share_semaphores: Mutex<HashMap<EndpointId, Arc<Semaphore>>>,
    /// The command an agent the network knocks on runs to answer.
    reply_command: Mutex<String>,
    /// What the app calls this network; invites carry it (`set_network_name`).
    network_name: Mutex<Option<String>>,
    /// Ticks when the members, their roles or names, or what the others offer or whether they
    /// answer, change.
    changed: watch::Sender<()>,
}

#[expect(clippy::disallowed_methods, reason = "the one place this crate locks, recovering a poisoned lock")]
fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Node {
    /// Starts this computer's node. State (its key and the roster) lives in `dir`. Messages for
    /// agents the app delivers to ([`Reach::App`]) come out of the returned inbox.
    pub async fn start(dir: &Path, connector: &Connector) -> Result<(Self, mpsc::Receiver<Message>)> {
        Self::start_with_options(dir, connector, NodeOptions::from_env()).await
    }

    /// Starts this computer's node with explicit [`NodeOptions`].
    pub async fn start_with_options(
        dir: &Path,
        connector: &Connector,
        options: NodeOptions,
    ) -> Result<(Self, mpsc::Receiver<Message>)> {
        std::fs::create_dir_all(dir)?;
        let key = endpoint::load_key(dir)?;
        let endpoint = endpoint::bind(dir, key, connector).await?;
        let (tx, rx) = mpsc::channel(INBOX_SIZE);
        let inner = Arc::new(Inner {
            endpoint: endpoint.clone(),
            dir: dir.to_path_buf(),
            roster: Mutex::new(Roster::load(dir)?),
            identity: Mutex::default(),
            sent_hello_gen: Mutex::default(),
            ready: AtomicBool::new(false),
            heard: Mutex::default(),
            seen: Mutex::default(),
            invites: Mutex::default(),
            guard: Mutex::default(),
            held: Mutex::default(),
            taken: Mutex::default(),
            rules: Mutex::default(),
            default_access: Mutex::new(rules::Access::Allow),
            asked: Mutex::default(),
            outbox: Mutex::default(),
            inbox: tx,
            manage_handler: Mutex::default(),
            profile_sync_handler: Mutex::default(),
            options,
            conns: Mutex::default(),
            conn_activity: Mutex::default(),
            peer_backoff: Mutex::default(),
            retry_notify: Arc::new(Notify::new()),
            dialing: Mutex::default(),
            workspace_handler: Mutex::default(),
            workspace_semaphores: Mutex::default(),
            remote_share_handler: Mutex::default(),
            remote_share_semaphores: Mutex::default(),
            reply_command: Mutex::new("codync-network".into()),
            network_name: Mutex::default(),
            changed: watch::Sender::new(()),
        });
        let router = Router::builder(endpoint).accept(ALPN, inbound::Handler(inner.clone())).spawn();
        endpoint::settle(&inner.endpoint, connector).await;
        inner.locate(inner.endpoint.addr())?;
        tokio::spawn(outbox::retry_loop(Arc::downgrade(&inner), std::time::SystemTime::now));
        tokio::spawn(endpoint::follow_addr(Arc::downgrade(&inner), inner.endpoint.watch_addr()));
        Ok((Self { inner, router }, rx))
    }

    pub fn id(&self) -> EndpointId {
        self.inner.endpoint.id()
    }

    /// This computer's name, once it is in a network.
    pub fn name(&self) -> Option<String> {
        locked(&self.inner.roster).as_ref().map(|r| r.name(&self.id()))
    }

    /// The network's id (its root key), once this computer is in one.
    pub fn network_id(&self) -> Option<String> {
        locked(&self.inner.roster).as_ref().map(|r| r.network.to_string())
    }

    pub fn role(&self) -> Option<Role> {
        locked(&self.inner.roster).as_ref().and_then(|r| r.role(&self.id()))
    }

    /// Starts a new network with this computer as its owner. Returns the recovery code: show it
    /// once; it is kept nowhere.
    pub fn create(&self, name: &str) -> Result<String> {
        let mut roster = locked(&self.inner.roster);
        if roster.is_some() {
            bail!("this computer is already in a network");
        }
        let key = self.inner.endpoint.secret_key();
        let addr = self.inner.sanitize_local_addr(self.inner.endpoint.addr());
        let (new, root) = Roster::create(key, check_name(name)?, addr, wire::now_ms());
        self.inner.save(&new)?;
        *roster = Some(new);
        Ok(roster::recovery_code(&root))
    }

    /// A one-time invite for another computer, good for an hour while this one stays on.
    pub fn invite(&self) -> Result<String> {
        let roster = self.inner.roster()?;
        if !roster.role(&self.id()).is_some_and(Role::invites) {
            bail!("only the owner and admins can invite computers");
        }
        let secret = wire::random_hex(16);
        locked(&self.inner.invites).insert(secret.clone(), Instant::now() + INVITE_FOR);
        let name = locked(&self.inner.network_name).clone();
        let addr = self.inner.sanitize_local_addr(self.inner.endpoint.addr());
        Ticket { network: roster.network, secret, addr, name }.encode()
    }

    pub async fn join(&self, ticket: &str, name: &str) -> Result<()> {
        if locked(&self.inner.roster).is_some() {
            bail!("this computer is already in a network");
        }
        let ticket = Ticket::decode(ticket)?;
        let request = Request::Join { network: ticket.network, secret: ticket.secret, name: check_name(name)? };
        let conn = conns::dial(&self.inner.endpoint, ticket.addr)
            .await
            .context("the inviting computer didn't answer; is it on?")?;
        let answer = conns::ask(&conn, &request).await;
        conn.close(0u32.into(), b"done");
        match answer? {
            Response::Welcome { roster } if roster.network == ticket.network => {
                let mut roster = roster.verified();
                if !roster.is_member(&self.id()) {
                    bail!("the inviting computer gave an unexpected answer");
                }
                // Where this computer is; nothing to add when it knows no address yet.
                let addr = self.inner.sanitize_local_addr(self.inner.endpoint.addr());
                let _ = roster.sign(self.inner.endpoint.secret_key(), wire::now_ms(), Change::Locate { addr });
                // Held across saving and keeping it, so whoever `changes` wakes sees it.
                let mut guard = locked(&self.inner.roster);
                self.inner.save(&roster)?;
                *guard = Some(roster);
                drop(guard);
                // Before the app offers its agents, a hello would tell the others it offers none
                // (and could land after the one that does): the first `set_agents` says it.
                if self.inner.ready.load(Ordering::Acquire) {
                    self.inner.clone().hello_all();
                }
                Ok(())
            }
            Response::Refused { reason } => bail!("{reason}"),
            _ => bail!("the inviting computer gave an unexpected answer"),
        }
    }

    /// Takes a computer out of the network for good. `cascade` also voids every computer it
    /// admitted: for one that was stolen.
    pub fn remove(&self, computer: &str, cascade: bool) -> Result<()> {
        let id = self.inner.member(computer)?;
        if id == self.id() {
            bail!("a computer can't remove itself; remove it from another one");
        }
        self.inner.change(Change::Remove { id, cascade }, "only the owner removes admins; admins remove members")
    }

    /// The owner makes a computer an admin: it can invite and remove members.
    pub fn promote(&self, computer: &str) -> Result<()> {
        let id = self.inner.member(computer)?;
        self.inner.change(Change::Promote { id }, "only the owner promotes computers")
    }

    /// Makes this computer the owner with the network's recovery code, for when the owner was
    /// lost. Remove the old one afterwards.
    pub fn recover(&self, code: &str) -> Result<()> {
        let root = roster::root_from_code(code)?;
        let mut guard = locked(&self.inner.roster);
        let roster = guard.as_mut().ok_or_else(|| anyhow!("this computer isn't in a network"))?;
        if root.public() != roster.network {
            bail!("that recovery code is for another network");
        }
        let name = roster.name(&self.id());
        roster.sign(&root, wire::now_ms(), Change::Owner { id: self.id(), name })?;
        self.inner.save(roster)?;
        drop(guard);
        self.inner.clone().hello_all();
        Ok(())
    }

    /// What this computer offers. The first call opens it to letters, and the others hear at once
    /// (the hello that catches up with them, which a computer that was off may need for a removal it
    /// missed), so what waited for it while it started comes now.
    pub fn set_agents(&self, agents: impl IntoIterator<Item = (Agent, Reach)>) {
        // A session the network knocks on is the kind its harness is, whatever the app said.
        let agents: Vec<(Agent, Reach)> = agents
            .into_iter()
            .map(|(mut agent, reach)| {
                if let Some(kind) = reach.kind() {
                    agent.kind = kind;
                }
                (agent, reach)
            })
            .collect();
        let after_offered: Vec<Agent> = agents.iter().map(|(a, _)| a.clone()).collect();
        let changed = {
            let mut id = locked(&self.inner.identity);
            let before_offered: Vec<Agent> = id.agents.iter().map(|(a, _)| a.clone()).collect();
            id.agents = agents;
            let changed = before_offered != after_offered;
            if changed {
                id.epoch = id.epoch.saturating_add(1);
            }
            changed
        };
        if changed {
            self.inner.changed.send_replace(());
        }
        if !self.inner.ready.swap(true, Ordering::AcqRel) || (changed && locked(&self.inner.roster).is_some()) {
            self.inner.clone().hello_all();
        }
    }

    /// Names the app sends letters as without offering them to the network: a hosted assistant that
    /// asks agents elsewhere but can't be asked itself. Answers to its letters still come back.
    pub fn set_senders(&self, senders: impl IntoIterator<Item = String>) {
        let next: Vec<String> = senders.into_iter().collect();
        let changed = {
            let mut id = locked(&self.inner.identity);
            if id.senders == next {
                false
            } else {
                id.senders = next;
                id.epoch = id.epoch.saturating_add(1);
                true
            }
        };
        if changed && self.inner.ready.load(Ordering::Acquire) && locked(&self.inner.roster).is_some() {
            self.inner.clone().hello_all();
        }
    }

    /// Registers a reserved handle for trusted local client-initiated RPCs (`manage_call_client`),
    /// distinct from all bots and `senders`.
    pub fn set_client_sender(&self, sender: Option<&str>) {
        let next = sender.and_then(directory::valid_handle);
        let changed = {
            let mut id = locked(&self.inner.identity);
            if id.client_sender == next {
                false
            } else {
                id.client_sender = next;
                id.epoch = id.epoch.saturating_add(1);
                true
            }
        };
        if changed && self.inner.ready.load(Ordering::Acquire) && locked(&self.inner.roster).is_some() {
            self.inner.clone().hello_all();
        }
    }

    /// Configures the exact set of local agent handles authorized for cross-computer team management.
    /// Once set, only handles in this list may invoke `manage_call` or be accepted as `ManageCaller::Agent`.
    pub fn set_managers(&self, managers: impl IntoIterator<Item = String>) {
        let next: Vec<String> = managers.into_iter().filter_map(|m| directory::valid_handle(&m)).collect();
        let changed = {
            let mut id = locked(&self.inner.identity);
            let next = Some(next);
            if id.managers == next {
                false
            } else {
                id.managers = next;
                id.epoch = id.epoch.saturating_add(1);
                true
            }
        };
        if changed && self.inner.ready.load(Ordering::Acquire) && locked(&self.inner.roster).is_some() {
            self.inner.clone().hello_all();
        }
    }

    /// Who on the other computers may write to this computer's agents, the first match deciding.
    /// Answers to this computer's own letters always pass, so a rule added while a request runs
    /// doesn't strand it.
    pub fn set_rules(&self, rules: Vec<Rule>) -> Result<()> {
        rules::check_all(&rules)?;
        *locked(&self.inner.rules) = rules;
        Ok(())
    }

    pub fn rules(&self) -> Vec<Rule> {
        locked(&self.inner.rules).clone()
    }

    /// What a sender no rule matches gets: `Allow` unless the app sets another (a Codync host sets `Auto`). Only an
    /// app that holds its agents to a ceiling should set `Auto` or `Ask`: a letter under one to a session the network
    /// knocks on is refused.
    pub fn set_default_access(&self, access: rules::Access) {
        *locked(&self.inner.default_access) = access;
    }

    pub fn default_access(&self) -> rules::Access {
        *locked(&self.inner.default_access)
    }

    /// How many handoffs a chain may have before this computer refuses to carry it on: the user's handoff limit,
    /// enforced on letters this computer sends and on letters it takes. Clamped to the range a setting may hold.
    pub fn set_max_hops(&self, limit: u8) {
        locked(&self.inner.guard).set_max_hops(limit);
    }

    pub fn max_hops(&self) -> u8 {
        locked(&self.inner.guard).max_hops()
    }

    /// What the app calls this network (`home`, `work`) when a computer is in several: the invites
    /// it makes carry the name, so the computer that joins can call it the same ([`crate::read_invite`]).
    pub fn set_network_name(&self, name: Option<String>) {
        *locked(&self.inner.network_name) = name;
    }

    /// The command agents the network knocks on run to reply (default `codync-network`).
    pub fn set_reply_command(&self, command: impl Into<String>) {
        *locked(&self.inner.reply_command) = command.into();
    }

    /// Every computer in the network, asked now for what it offers.
    pub async fn peers(&self) -> Result<Vec<Peer>> {
        self.inner.roster()?;
        self.inner.hello_each(self.inner.others()).await;
        Ok(self.directory())
    }

    /// Every computer in the network, as last heard, without asking anyone.
    pub fn directory(&self) -> Vec<Peer> {
        self.inner.directory()
    }

    /// Changes whenever what [`Node::directory`] shows does: a computer joins or leaves, a role
    /// or name changes, another computer offers different agents, or it starts or stops
    /// answering. Ticks only; read the directory for what changed.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.inner.changed.subscribe()
    }

    /// Where a bare agent name or a full `agent@computer` points: this computer first, then the
    /// directory. Refuses a name more than one computer has, naming them.
    pub fn resolve(&self, name: &str) -> Result<Address> {
        self.inner.resolve(name)
    }

    /// Sends a letter from one of the agents this computer offers. An answer (`reply_to`) may also
    /// come from one it no longer offers: renamed or gone while it worked, it still says how it ended.
    pub async fn send(&self, letter: Letter) -> Result<Sent> {
        if letter.reply_to.is_none() && !self.inner.owns_agent_sender(&letter.from) {
            bail!("{} isn't one of this computer's agents", letter.from);
        }
        // A reply carries on the chain of the letter it answers (one more handoff).
        let mut letter = letter;
        if letter.hops == 0
            && let Some(hops) = letter.reply_to.as_deref().and_then(|id| self.inner.hops_of(id))
        {
            letter.hops = hops.saturating_add(1);
        }
        locked(&self.inner.guard).check_hops(letter.hops).map_err(anyhow::Error::msg)?;
        let roster = locked(&self.inner.roster).clone();
        let id = match &roster {
            None => self.id(),
            Some(r) => {
                r.find(&letter.to.computer).ok_or_else(|| anyhow!("no computer called {}", letter.to.computer))?
            }
        };
        let local = id == self.id();
        let envelope = letter.seal(wire::now_ms());
        wire::check(&envelope)?;
        // A request, which an answer may come back to past the other computer's rules.
        if !local && envelope.wake && envelope.reply_to.is_none() {
            remember(&mut locked(&self.inner.asked), (envelope.id.clone(), id, envelope.from.clone()), HEARD_MAX);
        }
        let name = |id: &EndpointId| roster.as_ref().map_or_else(|| "this computer".into(), |r| r.name(id));
        let answer = if local {
            Ok(self.inner.take(id, envelope.clone()).await)
        } else {
            self.inner.call(id, &Request::Deliver { envelope: envelope.clone() }).await
        };
        match answer {
            Ok(Response::Stored) => Ok(Sent::Delivered),
            Ok(Response::Refused { reason }) => bail!("{} refused it: {reason}", name(&id)),
            Ok(Response::Later { reason }) if local => bail!("{reason}"),
            Ok(Response::Later { reason }) => {
                tracing::debug!(to = %name(&id), reason, "queued for a computer that is starting");
                self.inner.queue(id, envelope)?;
                Ok(Sent::Queued)
            }
            Ok(_) => bail!("{} gave an unexpected answer", name(&id)),
            Err(e) => {
                tracing::debug!(to = %name(&id), error = format!("{e:#}"), "queued for a computer that is away");
                self.inner.queue(id, envelope)?;
                Ok(Sent::Queued)
            }
        }
    }

    /// Registers a handler for incoming cross-computer `Request::Manage` RPCs.
    pub fn set_manage_handler<F, Fut>(&self, handler: F)
    where
        F: Fn(ManageRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<Value, String>> + Send + 'static,
    {
        *locked(&self.inner.manage_handler) = Some(Arc::new(move |req| Box::pin(handler(req))));
    }

    /// Sends a synchronous team-management RPC from an owned agent on this computer to `computer`,
    /// failing immediately without queueing if `computer` is unknown, removed, or offline, or if
    /// `from_agent` is not owned/authorized here.
    pub async fn manage_call(
        &self,
        computer: &str,
        from_agent: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let from_agent = from_agent.trim();
        if from_agent.is_empty() || from_agent.len() > wire::MAX_ADDRESS || from_agent.contains(char::is_whitespace) {
            bail!("invalid sender agent name");
        }
        if self.inner.is_client_sender(from_agent) {
            bail!("{from_agent} is reserved for client requests");
        }
        if !self.inner.owns_agent_sender(from_agent) {
            bail!("{from_agent} isn't one of this computer's agents");
        }
        if !self.inner.is_manager_allowed(from_agent) {
            bail!("{from_agent} is not authorized to manage remote computers");
        }
        self.manage_call_inner(computer, wire::ManageCaller::Agent, from_agent, payload, timeout).await
    }

    /// Sends a synchronous team-management RPC on behalf of the trusted local client handle
    /// configured via [`Node::set_client_sender`].
    pub async fn manage_call_client(&self, computer: &str, payload: Value, timeout: Duration) -> Result<Value> {
        let client = locked(&self.inner.identity).client_sender.as_deref().map(str::to_owned);
        let Some(client) = client else {
            bail!("this computer doesn't have a client sender configured");
        };
        self.manage_call_inner(computer, wire::ManageCaller::Client, &client, payload, timeout).await
    }

    async fn manage_call_inner(
        &self,
        computer: &str,
        caller: wire::ManageCaller,
        from_agent: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let roster = self.inner.roster()?;
        let id = roster.find(computer).ok_or_else(|| anyhow!("unknown target host '{computer}'"))?;
        let peer_name = roster.name(&id);
        if id == self.id() {
            bail!("'{peer_name}' is this computer");
        }
        if self.inner.is_known_offline(id) {
            bail!("target host '{peer_name}' is offline");
        }
        if self.inner.needs_hello(id) {
            match tokio::time::timeout(timeout, self.inner.hello(id)).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    bail!("target host '{peer_name}' is offline or unreachable: {e:#}");
                }
                Err(_) => {
                    self.inner.saw(id, None);
                    bail!("target host '{peer_name}' is offline or unreachable: timed out");
                }
            }
        }
        let request = Request::Manage { caller, from_agent: from_agent.to_owned(), payload };
        match self.inner.call_with_timeout(id, &request, timeout).await {
            Ok(Response::Manage { payload }) => Ok(payload),
            Ok(Response::Refused { reason } | Response::Later { reason }) => bail!("{reason}"),
            Ok(_) => bail!("{peer_name} gave an unexpected answer"),
            Err(e) => {
                self.inner.saw(id, None);
                bail!("target host '{peer_name}' is offline or unreachable: {e:#}");
            }
        }
    }

    /// Registers the host handler for inbound cross-machine workspace RPC calls.
    pub fn set_workspace_handler(&self, handler: Arc<dyn WorkspaceHandler>) {
        *locked(&self.inner.workspace_handler) = Some(handler);
    }

    /// Removes the inbound workspace handler.
    pub fn clear_workspace_handler(&self) {
        *locked(&self.inner.workspace_handler) = None;
    }

    /// Registers the host handler for inbound cross-machine read-only MCP/skill sharing RPC calls.
    pub fn set_remote_share_handler(&self, handler: Arc<dyn RemoteShareHandler>) {
        *locked(&self.inner.remote_share_handler) = Some(handler);
    }

    /// Removes the inbound remote-share handler.
    pub fn clear_remote_share_handler(&self) {
        *locked(&self.inner.remote_share_handler) = None;
    }

    /// Sends a synchronous read-only remote-share RPC to `computer` on behalf of `caller_agent`.
    pub async fn remote_share_op(
        &self,
        computer: &str,
        caller_agent: &str,
        op: RemoteShareRequest,
        timeout: Duration,
    ) -> Result<RemoteShareResponse> {
        if let Err((code, msg)) = wire::check_remote_share(caller_agent, &op) {
            return Ok(RemoteShareResponse::err(code, msg));
        }
        if !self.inner.owns_agent_sender(caller_agent) && !self.inner.is_client_sender(caller_agent) {
            bail!("{caller_agent} isn't an owned agent or client handle on this computer");
        }
        let roster = self.inner.roster()?;
        let id = roster.find(computer).ok_or_else(|| anyhow!("unknown target computer '{computer}'"))?;
        let peer_name = roster.name(&id);
        if id == self.id() {
            bail!("'{peer_name}' is this computer");
        }
        if self.inner.is_known_offline(id) {
            bail!("target computer '{peer_name}' is offline");
        }
        if self.inner.needs_hello(id) {
            match tokio::time::timeout(timeout, self.inner.hello(id)).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    bail!("target computer '{peer_name}' is offline or unreachable: {e:#}");
                }
                Err(_) => {
                    self.inner.saw(id, None);
                    bail!("target computer '{peer_name}' is offline or unreachable: timed out");
                }
            }
        }
        let request = Request::RemoteShare { caller_agent: caller_agent.to_owned(), op };
        match self.inner.call_with_timeout(id, &request, timeout).await {
            Ok(Response::RemoteShare(resp)) => Ok(resp),
            Ok(Response::Refused { reason }) => {
                let lower = reason.to_ascii_lowercase();
                let code = if lower.contains("does not support") || lower.contains("unsupported") {
                    RemoteShareErrorCode::Unsupported
                } else if lower.contains("removed") || lower.contains("not a member") {
                    RemoteShareErrorCode::UnauthorizedPeer
                } else {
                    RemoteShareErrorCode::AccessDenied
                };
                Ok(RemoteShareResponse::err(code, reason))
            }
            Ok(Response::Later { reason }) => Ok(RemoteShareResponse::err(RemoteShareErrorCode::Busy, reason)),
            Ok(_) => Ok(RemoteShareResponse::err(
                RemoteShareErrorCode::Unsupported,
                format!("{peer_name} gave an unexpected answer to remoteShare"),
            )),
            Err(e) => {
                let msg = format!("{e:#}");
                if msg.contains("unreadable frame") {
                    return Ok(RemoteShareResponse::err(
                        RemoteShareErrorCode::Unsupported,
                        format!("{peer_name} returned an unreadable response (it may not support remote sharing)"),
                    ));
                }
                self.inner.saw(id, None);
                bail!("target computer '{peer_name}' is offline or unreachable: {msg}");
            }
        }
    }

    /// Registers a handler for incoming cross-computer `Request::ProfileSync` RPCs.
    pub fn set_profile_sync_handler<F, Fut>(&self, handler: F)
    where
        F: Fn(ProfileSyncRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<Value, String>> + Send + 'static,
    {
        *locked(&self.inner.profile_sync_handler) = Some(Arc::new(move |req| Box::pin(handler(req))));
    }

    /// Sends a synchronous login profile sync RPC to `computer`, failing immediately without queueing
    /// if `computer` is unknown, removed, or offline.
    pub async fn profile_sync_call(&self, computer: &str, payload: Value, timeout: Duration) -> Result<Value> {
        wire::check_profile_sync_payload(&payload)?;
        let roster = self.inner.roster()?;
        let id = roster.find(computer).ok_or_else(|| anyhow!("unknown target host '{computer}'"))?;
        let peer_name = roster.name(&id);
        if id == self.id() {
            bail!("'{peer_name}' is this computer");
        }
        if self.inner.is_known_offline(id) {
            bail!("target host '{peer_name}' is offline");
        }
        let request = Request::ProfileSync { payload };
        match self.inner.call_with_timeout(id, &request, timeout).await {
            Ok(Response::ProfileSync { payload }) => Ok(payload),
            Ok(Response::Refused { reason } | Response::Later { reason }) => bail!("{reason}"),
            Ok(_) => bail!("{peer_name} gave an unexpected answer"),
            Err(e) => {
                self.inner.saw(id, None);
                bail!("target host '{peer_name}' is offline or unreachable: {e:#}");
            }
        }
    }

    /// Sends a synchronous workspace operation to `computer` on behalf of `caller_agent` in `group_id`.
    pub async fn workspace_op(
        &self,
        computer: &str,
        caller_agent: &str,
        group_id: &str,
        op: WorkspaceRequest,
    ) -> Result<WorkspaceResponse> {
        wire::check_workspace_op(caller_agent, group_id, &op)?;
        let roster = self.inner.roster()?;
        let target_id = roster.find(computer).ok_or_else(|| anyhow!("no computer called {computer}"))?;
        let my_id = self.id();
        if target_id == my_id {
            let handler = locked(&self.inner.workspace_handler).clone();
            let Some(handler) = handler else {
                return Ok(WorkspaceResponse::err(
                    WorkspaceErrorCode::WorkspaceNotBound,
                    "workspace handler is not registered on this node",
                ));
            };
            let peer_name = roster.name(&my_id);
            let ctx = WorkspaceRequestContext {
                peer_id: my_id,
                peer_name,
                caller_agent: caller_agent.to_owned(),
                group_id: group_id.to_owned(),
                op,
                cancelled: Arc::new(AtomicBool::new(false)),
            };
            return Ok(handler.handle(ctx).await);
        }
        let request = Request::WorkspaceOp { caller_agent: caller_agent.to_owned(), group_id: group_id.to_owned(), op };
        let target_name = roster.name(&target_id);
        match self.inner.call_workspace(target_id, &request).await? {
            Response::Workspace(resp) => Ok(resp),
            Response::Refused { reason } => Ok(WorkspaceResponse::err(WorkspaceErrorCode::UnauthorizedPeer, reason)),
            _ => bail!("{target_name} gave an unexpected answer to workspace_op"),
        }
    }

    /// Stops answering and closes the endpoint (leaving a network, or quitting).
    pub async fn shutdown(&self) {
        let _ = self.router.shutdown().await;
    }
}

impl Inner {
    fn roster(&self) -> Result<Roster> {
        locked(&self.roster).clone().ok_or_else(|| anyhow!("this computer isn't in a network yet"))
    }

    fn me(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Whether a letter from `peer` answers a request this computer sent there, from the agent
    /// the letter is for.
    pub(super) fn answers(&self, peer: EndpointId, envelope: &wire::Envelope) -> bool {
        let Some(id) = envelope.reply_to.as_deref() else { return false };
        locked(&self.asked).iter().any(|(sent, to, by)| sent == id && *to == peer && *by == envelope.to)
    }

    fn hops_of(&self, letter: &str) -> Option<u8> {
        locked(&self.heard).iter().rev().find(|(id, _)| id == letter).map(|(_, hops)| *hops)
    }

    fn heard(&self, letter: &str, hops: u8) {
        remember(&mut locked(&self.heard), (letter.to_owned(), hops), HEARD_MAX);
    }

    fn offered(&self) -> Vec<Agent> {
        locked(&self.identity).agents.iter().map(|(agent, _)| agent.clone()).collect()
    }

    fn local_hello(&self) -> LocalHello {
        let id = locked(&self.identity);
        let agents = id.agents.iter().map(|(agent, _)| agent.clone()).collect();
        LocalHello {
            epoch: id.epoch,
            agents,
            senders: id.senders.clone(),
            client: id.client_sender.clone(),
            managers: id.managers.clone(),
        }
    }

    fn owns_agent_sender(&self, from: &str) -> bool {
        let id = locked(&self.identity);
        if id.client_sender.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(from)) {
            return false;
        }
        id.agents.iter().any(|(a, _)| a.id == from) || id.senders.iter().any(|s| s == from)
    }

    fn is_client_sender(&self, from: &str) -> bool {
        locked(&self.identity).client_sender.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(from))
    }

    fn is_manager_allowed(&self, from: &str) -> bool {
        locked(&self.identity).managers.as_ref().is_none_or(|list| list.iter().any(|m| m == from))
    }

    fn needs_hello(&self, peer: EndpointId) -> bool {
        let current = locked(&self.identity).epoch;
        let sent = locked(&self.sent_hello_gen).get(&peer).copied().unwrap_or(0);
        sent < current
    }

    pub(super) fn mark_hello_sent(&self, peer: EndpointId, epoch: u64) {
        let mut map = locked(&self.sent_hello_gen);
        let entry = map.entry(peer).or_insert(0);
        if epoch > *entry {
            *entry = epoch;
        }
    }

    fn member(&self, computer: &str) -> Result<EndpointId> {
        self.roster()?.find(computer).ok_or_else(|| anyhow!("no computer called {computer}"))
    }

    /// Signs `change` as this computer, saves it and tells the others.
    fn change(self: &Arc<Self>, change: Change, refused: &str) -> Result<()> {
        let mut guard = locked(&self.roster);
        let roster = guard.as_mut().ok_or_else(|| anyhow!("this computer isn't in a network"))?;
        roster.sign(self.endpoint.secret_key(), wire::now_ms(), change).map_err(|_| anyhow!("{refused}"))?;
        self.save(roster)?;
        drop(guard);
        self.clone().hello_all();
        Ok(())
    }

    /// Keeps `roster` on disk and tells whoever watches [`Node::changes`]. Callers hold the roster
    /// lock until `roster` is the one kept in memory, so a watcher woken here reads it.
    fn save(&self, roster: &Roster) -> Result<()> {
        roster.save(&self.dir)?;
        self.close_outsiders(roster);
        self.changed.send_replace(());
        Ok(())
    }
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 40 || name.contains(roster::NOT_IN_NAMES) {
        bail!("a computer's name is 1–40 characters, without spaces, /, @ or .");
    }
    Ok(name.into())
}

/// Keeps `item` in a list of the newest `max`.
fn remember<T>(list: &mut VecDeque<T>, item: T, max: usize) {
    if list.len() >= max {
        list.pop_front();
    }
    list.push_back(item);
}

#[cfg(test)]
mod testing {
    use crate::reach::Reach;
    use crate::wire::{Agent, AgentKind};
    use std::time::Duration;

    /// An agent the app takes letters for.
    pub(super) fn agent(id: &str) -> (Agent, Reach) {
        (Agent { id: id.into(), name: id.into(), about: String::new(), kind: AgentKind::Codync }, Reach::App)
    }

    /// Waits up to 10 s until `done`.
    pub(super) async fn until(what: &str, done: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
    }
}
