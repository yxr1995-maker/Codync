//! This computer on codync-network: the user's other computers and the bots on them.
//!
//! A computer can be in several networks (`home`, `work`). Each one has its own node, with its
//! own key, roster, connector and rules, in its own folder, so the networks stay apart: members of
//! one can't tell this computer is in another, and nothing one network decides reaches the
//! others. No node runs until the user creates or joins a network. This computer's visible bots
//! are offered in every network, each under one address name (`reviewer`, so `reviewer@desk` from
//! elsewhere, or `reviewer@desk.home` to name the network), and the letters that reach them become
//! bot requests (`chat::team::remote`).

mod api;
mod handles;
pub mod remote_share;
pub(crate) mod saved;
pub mod sessions;
pub mod workspace_proxy;

use crate::LockExt;
use crate::hub::Hub;
use anyhow::{Context, Result, anyhow, bail};
use codync_network::{Address, Agent, AgentKind, Connector, Node, Peer, Reach};
use serde_json::json;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use api::{
    create, emit, invite, invite_for_cloud, is_in, join, leave, peers, promote, recover, remove, set_rules, status,
    view,
};
pub use handles::{MAX_LEN, handle, numbered};

/// Every address name ever given to one of this computer's bots (name → bot id).
const KV_HANDLES: &str = "network_handles";
/// Reserved network sender handle for desktop/client-initiated remote actions (`remote_create_from_client`).
/// Never assigned to a bot, session, or cloud assistant, and never accepted from agent callers.
pub(crate) const CLIENT_HANDLE: &str = "codync-desktop";
/// How long what the other computers offer is good for before a listing asks them again.
const FRESH_FOR: Duration = Duration::from_mins(1);
/// How long a listing waits for computers it has never heard from.
const FIRST_LOOK: Duration = Duration::from_secs(5);

/// Why what the other computers offer is to be asked again.
enum Due {
    /// Never asked since the host started: a listing waits for the answers.
    First,
    /// Asked more than `FRESH_FOR` ago.
    Again,
}

/// One network this computer is in.
#[derive(Clone)]
pub struct Slot {
    /// Its folder in the data directory, and its id in the API.
    pub id: String,
    /// What the user calls it (`home`), unique on this computer.
    pub name: String,
    pub connector: Connector,
    pub node: Arc<Node>,
}

#[derive(Default)]
pub struct Network {
    /// The first is the default: bare names look there first.
    slots: Mutex<Vec<Slot>>,
    asked: Mutex<Option<Instant>>,
    handles: Mutex<handles::Handles>,
    /// Names this computer sends letters as without offering them (`Node::set_senders`): the cloud
    /// assistant, and agents that aren't bots (`codync-host mcp network`).
    senders: Mutex<BTreeSet<String>>,
    /// The address names of the bots kept off the network (Offered to the network off): they
    /// still message the others and hear back.
    unoffered: Mutex<Vec<String>>,
    /// One change to the saved networks at a time: create, join, leave, rules.
    pub(crate) changing: tokio::sync::Mutex<()>,
    /// Coding agents' sessions on this computer, with their mail.
    pub sessions: sessions::Sessions,
}

/// Who a `message_bot` request is for.
pub enum Recipient {
    /// One of this computer's bots, by id (whether it exists is the caller's to check).
    Here(String),
    There(Target),
}

/// A bot on another computer, and the network the letter goes through.
#[derive(Clone)]
pub struct Target {
    pub network: String,
    pub address: Address,
}

/// Where a cross-computer `manage` call (`targetHost`) points.
pub enum ManageTarget {
    Here,
    There { slot: Slot, computer: String },
}

impl Network {
    pub fn slots(&self) -> Vec<Slot> {
        self.slots.locked().clone()
    }

    /// Updates the handoff limit and applies it to every registered network node under `slots` so
    /// concurrent `take_in` registration cannot miss an update or overwrite it with a stale limit.
    pub fn set_max_hops(&self, team: &crate::chat::team::Requests, limit: u8) {
        let slots = self.slots.locked();
        team.set_max_hops(limit);
        for slot in slots.iter() {
            slot.node.set_max_hops(limit);
        }
    }

    /// Registers `slot` and synchronizes its `max_hops` from `team` atomically under `slots`.
    fn register_slot(&self, slot: Slot, team: &crate::chat::team::Requests) {
        let mut slots = self.slots.locked();
        slot.node.set_max_hops(team.max_hops());
        slots.push(slot);
    }

    /// A network by its id or its name; the only one when `which` is `None`.
    pub fn slot(&self, which: Option<&str>) -> Result<Slot> {
        let slots = self.slots.locked();
        match which {
            Some(w) => slots.iter().find(|s| s.id == w || s.name.eq_ignore_ascii_case(w)).cloned().ok_or_else(|| {
                let names: Vec<&str> = slots.iter().map(|s| s.name.as_str()).collect();
                anyhow!("no network called {w} here (this computer is in: {})", list(&names))
            }),
            None => match &slots[..] {
                [only] => Ok(only.clone()),
                [] => bail!("this computer isn't in a network: create one or join with an invite"),
                many => {
                    let names: Vec<&str> = many.iter().map(|s| s.name.as_str()).collect();
                    bail!("this computer is in several networks ({}): say which", list(&names))
                }
            },
        }
    }

    /// The address name of one of this computer's bots.
    pub fn handle_of(&self, bot: &str) -> Option<String> {
        self.handles.locked().handle(bot)
    }

    /// This computer's name in its first network, if it is in one.
    pub fn my_name(&self) -> Option<String> {
        self.slots.locked().first().and_then(|s| s.node.name())
    }

    /// The other computers and their bots in every network, as last heard; refreshed in the
    /// background when stale, and waited for (briefly) the first time. A computer in several
    /// networks names each of their computers with the network (`desk.home`).
    pub async fn directory(&self) -> Vec<Peer> {
        let slots = self.slots();
        match self.due() {
            Some(Due::First) => {
                let asks = slots.iter().map(|s| s.node.peers());
                let _ = tokio::time::timeout(FIRST_LOOK, futures::future::join_all(asks)).await;
            }
            Some(Due::Again) => {
                for slot in &slots {
                    let node = slot.node.clone();
                    tokio::spawn(async move { node.peers().await });
                }
            }
            None => {}
        }
        let several = slots.len() > 1;
        slots
            .iter()
            .flat_map(|s| {
                s.node.directory().into_iter().filter(|p| !p.me).map(move |mut p| {
                    // `x@cloud` is always a cloud assistant: a computer called cloud is named with its network.
                    if several || is_cloud(&p.name) {
                        p.name = qualified(&p.name, &s.name);
                    }
                    p
                })
            })
            .collect()
    }

    /// Whether what the other computers offer is due to be asked again; counted as asked from now.
    fn due(&self) -> Option<Due> {
        let mut asked = self.asked.locked();
        let due = match *asked {
            None => Due::First,
            Some(at) if at.elapsed() >= FRESH_FOR => Due::Again,
            Some(_) => return None,
        };
        *asked = Some(Instant::now());
        Some(due)
    }

    /// Where `name` points. A bot id or address name of this computer's is here, and so is a bare
    /// name no network offers. `name@computer` is that computer in whichever network has it, and
    /// `name@computer.network` names the network; a bare name one other computer offers is there.
    /// Refuses a name that two networks would both take, naming the full addresses.
    pub fn recipient(&self, name: &str) -> Result<Recipient> {
        let (handle, at) = split_address(name);
        let here = self.handles.locked().bot(handle);
        let local = || Ok(Recipient::Here(here.clone().unwrap_or_else(|| name.to_owned())));
        if at.is_none() && here.is_some() {
            return local();
        }
        let (computer, network) = at.map_or((None, None), |(computer, network)| (Some(computer), network));
        let slots = match network {
            Some(n) => vec![self.slot(Some(n))?],
            None => self.slots(),
        };
        let mut found: Vec<Target> = Vec::new();
        let mut errors = Vec::new();
        for slot in &slots {
            let ask = computer.map_or_else(|| handle.to_owned(), |c| format!("{handle}@{c}"));
            match slot.node.resolve(&ask) {
                Ok(address) if slot.node.name().as_deref() == Some(&address.computer) => return local(),
                Ok(address) => found.push(Target { network: slot.id.clone(), address }),
                Err(error) => errors.push(error),
            }
        }
        match &found[..] {
            [] if computer.is_none() => local(),
            [] => Err(errors.into_iter().next().unwrap_or_else(|| anyhow!("this computer isn't in a network"))),
            [only] => Ok(Recipient::There(only.clone())),
            many => {
                let names: Vec<String> = many.iter().map(|t| self.full_address(t)).collect();
                bail!("more than one network has {name}: {}; use the full address", list(&names))
            }
        }
    }

    /// Resolves `target_host` (`"<computer>"` or `"<computer>.<network>"`) for cross-computer `manage` calls.
    /// Rejects unknown, unpaired, ambiguous, or offline hosts cleanly without queueing.
    pub fn manage_target(&self, target_host: &str) -> Result<ManageTarget> {
        let raw = target_host.trim();
        if raw.is_empty() || raw.contains(['@', '/', ' ']) {
            bail!("invalid targetHost: '{target_host}'");
        }
        let (computer, network) = split_computer(raw);
        if computer.is_empty() || is_cloud(computer) {
            bail!("invalid targetHost: '{target_host}'");
        }
        let slots = match network {
            Some(n) => vec![self.slot(Some(n))?],
            None => self.slots(),
        };
        if slots.iter().any(|s| s.node.name().is_some_and(|me| me.eq_ignore_ascii_case(computer))) {
            return Ok(ManageTarget::Here);
        }
        let mut matches: Vec<(Slot, Peer)> = Vec::new();
        for slot in &slots {
            for peer in slot.node.directory().into_iter().filter(|p| !p.me) {
                if peer.name.eq_ignore_ascii_case(computer) {
                    matches.push((slot.clone(), peer));
                }
            }
        }
        if matches.is_empty()
            && network.is_none()
            && (computer.eq_ignore_ascii_case("local")
                || computer.eq_ignore_ascii_case("localhost")
                || (slots.is_empty() && computer.eq_ignore_ascii_case(&default_name())))
        {
            return Ok(ManageTarget::Here);
        }
        match matches.as_slice() {
            [] if slots.is_empty() => {
                bail!("unknown target host '{target_host}': this computer isn't in a network")
            }
            [] => bail!("unknown target host '{target_host}': not paired in this network"),
            [(slot, peer)] => {
                if !peer.online {
                    bail!("target host '{}' is offline", peer.name);
                }
                Ok(ManageTarget::There { slot: slot.clone(), computer: peer.name.clone() })
            }
            many => {
                let names: Vec<String> = many.iter().map(|(s, p)| qualified(&p.name, &s.name)).collect();
                bail!("more than one network has {computer}: {}; use '<computer>.<network>'", list(&names))
            }
        }
    }

    /// How a target reads in listings and chats: `agent@computer`, with the network
    /// (`agent@computer.home`) while this computer is in several.
    pub fn address_text(&self, target: &Target) -> String {
        let several = self.slots.locked().len() > 1;
        if several || is_cloud(&target.address.computer) {
            self.full_address(target)
        } else {
            target.address.to_string()
        }
    }

    /// `agent@computer.network`.
    fn full_address(&self, target: &Target) -> String {
        let network = self.slot(Some(&target.network)).map_or_else(|_| target.network.clone(), |s| s.name);
        format!("{}@{}", target.address.agent, qualified(&target.address.computer, &network))
    }

    /// Lets this computer send letters as `name` without offering it, unless a bot or reserved client handle goes by it.
    pub fn send_as(&self, name: &str) -> Result<()> {
        if name.trim().eq_ignore_ascii_case(CLIENT_HANDLE) {
            bail!("{name} is reserved for client actions and cannot be claimed by an agent or session");
        }
        if let Some(bot) = self.bot_for(name) {
            bail!("a bot here ({bot}) already goes by {name} on the network: give the agent another name");
        }
        if self.senders.locked().insert(name.to_owned()) {
            self.share_senders();
        }
        Ok(())
    }

    /// Tells every network's node who this computer sends as without offering: `send_as`'s names
    /// and the bots kept off the network.
    fn share_senders(&self) {
        let mut senders: Vec<String> = self.senders.locked().iter().cloned().collect();
        senders.extend(self.unoffered.locked().iter().cloned());
        for slot in self.slots() {
            slot.node.set_senders(senders.clone());
        }
    }

    /// An address name no bot or session was ever given, from `base`, kept for `owner` (a
    /// session's key) from now on: a bot never takes it, also after the session is renamed.
    pub fn reserve(&self, store: &crate::store::Store, base: &str, owner: &str) -> Result<String> {
        // The lock `publish` holds while it gives the bots theirs.
        let _handles = self.handles.locked();
        let mut given = given_handles(store);
        // Nor a bot's id, which a message names it by too.
        let free = numbered(base, given.len(), |h| !given.contains_key(h) && !matches!(store.bot(h), Ok(Some(_))));
        given.insert(free.clone(), owner.to_owned());
        store.kv_set(KV_HANDLES, &json!(given).to_string()).context("couldn't save the address names")?;
        Ok(free)
    }

    /// Keeps the address name `name` for `owner` (a cloud assistant's `cloud:<clientId>`), as the account gave it:
    /// never numbered, and never taken from a bot or session that already has it (a bare `name` then names that one,
    /// and `name@cloud` still the assistant). True when `owner` holds it.
    pub fn claim(&self, store: &crate::store::Store, name: &str, owner: &str) -> Result<bool> {
        if name.trim().eq_ignore_ascii_case(CLIENT_HANDLE) {
            return Ok(false);
        }
        let _handles = self.handles.locked();
        let mut given = given_handles(store);
        if let Some(holder) = given.get(name) {
            return Ok(holder == owner);
        }
        if matches!(store.bot(name), Ok(Some(_))) {
            return Ok(false);
        }
        given.insert(name.to_owned(), owner.to_owned());
        store.kv_set(KV_HANDLES, &json!(given).to_string()).context("couldn't save the address names")?;
        Ok(true)
    }
}

/// How a remote member in a group chat looks in this computer's network directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteMemberInfo {
    pub name: String,
    pub about: String,
    pub computer: String,
    pub kind: AgentKind,
}

impl Network {
    /// Looks up a remote member (`agent@computer` or `agent@computer.network`) in the current cached directory.
    pub fn remote_member_info(&self, id: &str) -> Option<RemoteMemberInfo> {
        let (agent, Some((computer, network))) = split_address(id) else {
            return None;
        };
        let slots = self.slots();
        let candidates: Vec<&Slot> = match network {
            Some(net) => slots.iter().filter(|s| s.id == net || s.name.eq_ignore_ascii_case(net)).collect(),
            None => slots.iter().collect(),
        };
        for slot in candidates {
            for peer in slot.node.directory().into_iter().filter(|p| !p.me) {
                if peer.name.eq_ignore_ascii_case(computer)
                    && let Some(found) = peer.agents.into_iter().find(|a| a.id.eq_ignore_ascii_case(agent))
                {
                    return Some(RemoteMemberInfo {
                        name: found.name,
                        about: found.about,
                        computer: peer.name,
                        kind: found.kind,
                    });
                }
            }
        }
        None
    }

    /// This computer's bot behind an address name, if any.
    pub fn bot_for(&self, handle: &str) -> Option<String> {
        self.handles.locked().bot(handle)
    }

    /// Executes a remote group workspace file operation over QUIC RPC against `host_computer`
    /// (`"peer"` or `"peer.network"`).
    pub async fn workspace_op(
        &self,
        host_computer: &str,
        caller_agent: &str,
        group_id: &str,
        op: codync_network::WorkspaceRequest,
    ) -> Result<codync_network::WorkspaceResponse> {
        let (computer, network) = split_computer(host_computer);
        let slots = match network {
            Some(n) => vec![self.slot(Some(n))?],
            None => self.slots(),
        };
        let mut matched: Vec<(Slot, String)> = Vec::new();
        for slot in slots {
            if let Some(peer) =
                slot.node.directory().into_iter().find(|p| !p.me && p.name.eq_ignore_ascii_case(computer))
            {
                matched.push((slot, peer.name));
            }
        }
        match &matched[..] {
            [] => bail!("remote computer {host_computer} is not reachable in any network"),
            [(slot, peer_name)] => slot.node.workspace_op(peer_name, caller_agent, group_id, op).await,
            many => {
                let names: Vec<String> = many.iter().map(|(s, p)| qualified(p, &s.name)).collect();
                bail!("more than one network has {host_computer}: {}; use computer.network", list(&names))
            }
        }
    }

    /// Every paired remote computer known across all joined networks.
    pub fn profile_sync_peers(&self) -> Vec<(Slot, Peer)> {
        self.slots()
            .into_iter()
            .flat_map(|slot| slot.node.directory().into_iter().filter(|p| !p.me).map(move |peer| (slot.clone(), peer)))
            .collect()
    }

    /// Online paired remote computers eligible for cross-machine read-only MCP/skill discovery.
    pub fn remote_share_peers(&self) -> Vec<(Slot, Peer)> {
        self.profile_sync_peers().into_iter().filter(|(_, p)| p.online).collect()
    }

    /// Sends a synchronous read-only remote-share RPC to `target` (`"<computer>"`, `"<computer>.<network>"`,
    /// or `"<endpointId>"`).
    pub async fn remote_share_op(
        &self,
        target: &str,
        caller_agent: &str,
        op: codync_network::RemoteShareRequest,
        timeout: Duration,
    ) -> Result<(Slot, Peer, codync_network::RemoteShareResponse)> {
        let (slot, peer) = self.resolve_profile_sync_peer(target)?;
        let resp = slot.node.remote_share_op(&peer.name, caller_agent, op, timeout).await?;
        Ok((slot, peer, resp))
    }

    /// Resolves a paired peer for login profile sync / OAuth push (`"<computer>"`, `"<computer>.<network>"`,
    /// or `"<endpointId>"`). Rejects unknown, local, ambiguous, or offline targets.
    pub fn resolve_profile_sync_peer(&self, target: &str) -> Result<(Slot, Peer)> {
        let raw = target.trim();
        if raw.is_empty() || raw.contains(['@', '/']) || raw.chars().any(char::is_whitespace) {
            bail!("invalid target computer: '{target}'");
        }
        let (computer, network) = split_computer(raw);
        if computer.is_empty() || (network.is_none() && is_cloud(computer)) {
            bail!("invalid target computer: '{target}'");
        }
        let slots = match network {
            Some(n) => vec![self.slot(Some(n))?],
            None => self.slots(),
        };
        if slots.is_empty() {
            bail!("unknown target computer '{target}': this computer isn't in a network");
        }
        if slots.iter().any(|s| {
            s.node.name().is_some_and(|me| me.eq_ignore_ascii_case(computer))
                || s.node.id().to_string().eq_ignore_ascii_case(raw)
        }) || (network.is_none()
            && (computer.eq_ignore_ascii_case("local") || computer.eq_ignore_ascii_case("localhost")))
        {
            bail!("'{target}' is this computer; specify a remote peer");
        }
        let mut matches: Vec<(Slot, Peer)> = Vec::new();
        for slot in &slots {
            for peer in slot.node.directory().into_iter().filter(|p| !p.me) {
                let id_str = peer.id.to_string();
                let matches_peer = peer.name.eq_ignore_ascii_case(computer)
                    || (network.is_none()
                        && (id_str.eq_ignore_ascii_case(raw) || (raw.len() >= 6 && id_str.starts_with(raw))));
                if matches_peer {
                    matches.push((slot.clone(), peer));
                }
            }
        }
        match matches.as_slice() {
            [] => bail!("unknown target computer '{target}': not paired in this network"),
            [(slot, peer)] => {
                if !peer.online {
                    bail!("target computer '{}' is offline", peer.name);
                }
                Ok((slot.clone(), peer.clone()))
            }
            many => {
                let names: Vec<String> = many.iter().map(|(s, p)| qualified(&p.name, &s.name)).collect();
                bail!("more than one network has {computer}: {}; use '<computer>.<network>'", list(&names))
            }
        }
    }
}

/// What follows the `@` of a cloud assistant's address. Never a computer's: one called `cloud` is `x@cloud.<network>`.
pub const CLOUD: &str = "cloud";

/// Whether a computer's name is `cloud`, which bare means the cloud assistants (`x@cloud`).
fn is_cloud(computer: &str) -> bool {
    computer.eq_ignore_ascii_case(CLOUD)
}

/// `computer.network`: a computer named with its network, while this computer is in several.
fn qualified(computer: &str, network: &str) -> String {
    format!("{computer}.{network}")
}

/// `desk.home` → (`desk`, `home`); a bare `desk` names no network.
pub fn split_computer(at: &str) -> (&str, Option<&str>) {
    at.split_once('.').map_or((at, None), |(computer, network)| (computer, Some(network)))
}

/// `name`, `name@computer` or `name@computer.network`, in parts.
pub fn split_address(name: &str) -> (&str, Option<(&str, Option<&str>)>) {
    name.rsplit_once('@').map_or((name, None), |(handle, at)| (handle, Some(split_computer(at))))
}

/// Whether `id` is a valid remote network agent address (`agent@computer` or `agent@computer.network`),
/// excluding cloud-assistant addresses (`x@cloud`).
pub fn is_remote_address(id: &str) -> bool {
    let (agent, Some((computer, network))) = split_address(id) else {
        return false;
    };
    let valid_part = |s: &str| !s.is_empty() && !s.contains(char::is_whitespace);
    !id.is_empty()
        && id.len() <= codync_network::MAX_ADDRESS
        && !agent.contains('@')
        && valid_part(agent)
        && valid_part(computer)
        && network.is_none_or(valid_part)
        && !(is_cloud(computer) && network.is_none())
}

/// `a, b and c`.
fn list(names: &[impl AsRef<str>]) -> String {
    let names: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
    match &names[..] {
        [] => "none".into(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What a computer no rule matches gets: its bots' requests, and their answers, run under the `auto` ceiling
/// ([ceilings](../../../docs/features/codync-network.md#ceilings-auto-and-ask)).
pub const DEFAULT_ACCESS: codync_network::Access = codync_network::Access::Auto;

/// Starts the node of every network this computer is in.
pub async fn start(hub: &Arc<Hub>) {
    api::follow_live(hub);
    if let Err(error) = saved::migrate(&hub.store, &crate::service::data_dir()) {
        tracing::warn!(error = format!("{error:#}"), "couldn't keep the network this computer was in");
    }
    // Before any node takes its rules from the table.
    if let Err(error) = crate::access::migrate::run(hub) {
        tracing::warn!(error = format!("{error:#}"), "couldn't make the access rules from the settings before them");
    }
    for saved in saved::load(&hub.store) {
        let id = saved.id.clone();
        match boot(hub, &saved).await {
            Ok(slot) if !saved.auto_default => keep_members(hub, &slot).await,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(network = id, error = format!("{error:#}"), "couldn't start a network");
                crate::analytics::network_failed(hub, crate::analytics::NetworkStage::Start);
            }
        }
    }
}

/// A network saved before the `auto` default keeps the computers already in it at `allow` (what they had), once.
async fn keep_members(hub: &Hub, slot: &Slot) {
    let _one = hub.network.changing.lock().await;
    let members: Vec<String> = slot.node.directory().into_iter().filter(|p| !p.me).map(|p| p.name).collect();
    let rules = saved::kept_members(slot.node.rules(), &members);
    let kept = slot.node.set_rules(rules.clone()).and_then(|()| {
        crate::access::set_network(&hub.store, &slot.id, &rules)?;
        saved::update(&hub.store, &slot.id, |saved| saved.auto_default = true)
    });
    match kept {
        Ok(()) => {
            tracing::info!(network = slot.name, kept = members.len(), "computers already in the network keep allow");
        }
        Err(error) => {
            tracing::warn!(error = format!("{error:#}"), "couldn't keep the network's computers at allow");
            crate::analytics::network_failed(hub, crate::analytics::NetworkStage::Migrate);
        }
    }
}

/// Starts one network's node and takes it in.
async fn boot(hub: &Arc<Hub>, saved: &saved::Saved) -> Result<Slot> {
    let (node, inbox) = start_node(saved).await?;
    Ok(take_in(hub, saved, node, inbox))
}

fn merge_node_options(mut options: codync_network::NodeOptions, saved: &saved::Saved) -> codync_network::NodeOptions {
    for (peer, addrs) in &saved.peer_overrides {
        options.add_peer_addr_strs(peer, addrs);
    }
    options.add_advertise_addr_strs(&saved.advertised_addrs);
    options
}

fn node_options_for(saved: &saved::Saved) -> codync_network::NodeOptions {
    merge_node_options(codync_network::NodeOptions::from_env(), saved)
}

async fn start_node(saved: &saved::Saved) -> Result<(Node, tokio::sync::mpsc::Receiver<codync_network::Message>)> {
    Node::start_with_options(&saved::dir(&saved.id), &saved.connector, node_options_for(saved))
        .await
        .context("couldn't start the network")
}

/// A started node becomes one of this computer's networks: its rules and name, what this computer
/// offers and sends as, and the letters that reach it.
pub(crate) fn take_in(
    hub: &Arc<Hub>,
    saved: &saved::Saved,
    node: Node,
    inbox: tokio::sync::mpsc::Receiver<codync_network::Message>,
) -> Slot {
    node.set_default_access(DEFAULT_ACCESS);
    node.set_max_hops(hub.team.max_hops());
    if let Err(error) = node.set_rules(crate::access::network_rules(&hub.store, &saved.id)) {
        tracing::warn!(error = format!("{error:#}"), "couldn't apply the network's rules; none apply");
    }
    node.set_network_name(Some(saved.name.clone()));
    node.set_client_sender(Some(CLIENT_HANDLE));
    register_manage_handler(hub, &node);
    register_profile_sync_handler(hub, &node);
    let (id, name, connector) = (saved.id.clone(), saved.name.clone(), saved.connector.clone());
    let slot = Slot { id, name, connector, node: Arc::new(node) };
    slot.node
        .set_workspace_handler(Arc::new(workspace_proxy::HostWorkspaceHandler::new(hub.clone(), slot.name.clone())));
    slot.node
        .set_remote_share_handler(Arc::new(remote_share::HostRemoteShareHandler::new(hub.clone(), slot.name.clone())));
    hub.network.register_slot(slot.clone(), &hub.team);
    tokio::spawn(watch(hub.clone(), slot.node.changes()));
    publish(hub);
    tokio::spawn(crate::chat::team::remote::listen(hub.clone(), slot.id.clone(), inbox));
    tracing::info!(network = slot.name, computer = slot.node.name().as_deref().unwrap_or("(none yet)"), "network on");
    slot
}

pub(crate) fn register_manage_handler(hub: &Arc<Hub>, node: &Node) {
    let weak = Arc::downgrade(hub);
    node.set_manage_handler(move |req| {
        let weak = weak.clone();
        async move {
            let Some(hub) = weak.upgrade() else {
                return Err("host is shutting down".to_owned());
            };
            crate::chat::manage::handle_remote(&hub, req).await.map_err(|e| format!("{e:#}"))
        }
    });
}

#[cfg(test)]
pub(crate) fn attach_test_node(hub: &Arc<Hub>, id: &str, name: &str, node: Node) -> Slot {
    node.set_client_sender(Some(CLIENT_HANDLE));
    register_manage_handler(hub, &node);
    register_profile_sync_handler(hub, &node);
    let slot = Slot { id: id.into(), name: name.into(), connector: Connector::Private, node: Arc::new(node) };
    slot.node
        .set_remote_share_handler(Arc::new(remote_share::HostRemoteShareHandler::new(hub.clone(), slot.name.clone())));
    hub.network.register_slot(slot.clone(), &hub.team);
    publish(hub);
    slot
}

pub(crate) fn register_profile_sync_handler(hub: &Arc<Hub>, node: &Node) {
    let weak = Arc::downgrade(hub);
    node.set_profile_sync_handler(move |req| {
        let weak = weak.clone();
        async move {
            let Some(hub) = weak.upgrade() else {
                return Err("host is shutting down".to_owned());
            };
            crate::agent::profile_sync::handle_incoming(&hub, req).await.map_err(|e| format!("{e:#}"))
        }
    });
}

/// Tells this computer's apps and paired phones what the networks look like now, after every
/// change a node reports. Ends when the node goes (leaving the network).
async fn watch(hub: Arc<Hub>, mut changes: tokio::sync::watch::Receiver<()>) {
    while changes.changed().await.is_ok() {
        emit(&hub);
        crate::agent::profile_sync::on_network_changed(hub.clone());
    }
}

/// Offers this computer's visible bots to every network, under their address names, except those
/// kept off it, which only send. Called after every change to a bot's name, description,
/// visibility or network switch.
pub fn publish(hub: &Hub) {
    // One at a time, from reading the bots and sessions to offering them: an older list can't
    // land after a newer one. ponytail: one lock for every hub in the process; per hub if tests mind.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.locked();
    let slots = hub.network.slots();
    if slots.is_empty() {
        return;
    }
    let bots = match crate::chat::team::visible_bots(&hub.store) {
        Ok(bots) => bots,
        Err(error) => {
            tracing::warn!(error = format!("{error:#}"), "couldn't offer the bots to the network");
            return;
        }
    };
    let mut handles = hub.network.handles.locked();
    let mut given = given_handles(&hub.store);
    let before = given.len();
    *handles = handles::Handles::of(bots.iter().map(|b| (b.id.clone(), b.name.clone())), &mut given);
    if given.len() != before
        && let Err(error) = hub.store.kv_set(KV_HANDLES, &json!(given).to_string())
    {
        tracing::warn!(error = format!("{error:#}"), "couldn't save the bots' address names");
    }
    let (offered, kept_off): (Vec<_>, Vec<_>) = bots.iter().partition(|b| b.offered_to_network);
    let task_endpoints: Vec<_> = offered
        .iter()
        .filter_map(|b| {
            handles.handle(&b.id).map(|id| {
                (
                    Agent {
                        id: crate::chat::team::delegation::endpoint(&id),
                        name: "isolated group delegation".into(),
                        about: "Versioned single-hop group task endpoint".into(),
                        kind: AgentKind::Other,
                    },
                    Reach::App,
                )
            })
        })
        .collect();
    let agents: Vec<(Agent, Reach)> = offered
        .into_iter()
        .filter_map(|b| {
            let id = handles.handle(&b.id)?;
            let about = b.description.clone();
            Some((Agent { id, name: b.name.clone(), about, kind: AgentKind::Codync }, Reach::App))
        })
        .collect();
    let managers: Vec<String> = bots.iter().filter(|b| b.manage_team).filter_map(|b| handles.handle(&b.id)).collect();
    *hub.network.unoffered.locked() = kept_off.iter().filter_map(|b| handles.handle(&b.id)).collect();
    drop(handles);
    hub.network.share_senders();
    let sessions: Vec<_> = hub.network.sessions.all(&hub.store).into_iter().filter(|s| !s.temporary).collect();
    for slot in slots {
        // A session is offered only where a rule opens it by name ([`codync_network::rules::opens`]).
        let rules = slot.node.rules();
        let opened = sessions.iter().filter(|s| codync_network::rules::opens(&rules, &s.address)).map(|s| {
            let name = s.title.clone().unwrap_or_else(|| s.address.clone());
            let agent = Agent { id: s.address.clone(), name, about: String::new(), kind: s.kind };
            (agent, Reach::Mailbox { session: s.key.clone() })
        });
        slot.node.set_managers(managers.clone());
        slot.node
            .set_agents(agents.iter().cloned().chain(task_endpoints.iter().cloned()).chain(opened).collect::<Vec<_>>());
    }
}

/// Every address name ever given out (name → bot id, or a session's key).
fn given_handles(store: &crate::store::Store) -> HashMap<String, String> {
    let mut given: HashMap<String, String> =
        store.kv_get(KV_HANDLES).and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
    // The cloud assistant's address name never goes to a bot (`chat::team::assistant::HANDLE`).
    given.insert(crate::chat::team::assistant::HANDLE.into(), "reserved:assistant".into());
    // The desktop/client identity handle never goes to a bot or session (`CLIENT_HANDLE`).
    given.insert(CLIENT_HANDLE.into(), "reserved:client".into());
    given
}

/// This computer's host name, as a network name can hold it.
fn default_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    handle(host.split('.').next().unwrap_or("computer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_split_into_their_parts() {
        assert_eq!(split_address("reviewer"), ("reviewer", None));
        assert_eq!(split_address("reviewer@desk"), ("reviewer", Some(("desk", None))));
        assert_eq!(split_address("reviewer@desk.home"), ("reviewer", Some(("desk", Some("home")))));
        assert_eq!(split_computer(&qualified("desk", "home")), ("desk", Some("home")));
    }

    #[tokio::test]
    async fn a_computer_in_two_networks_finds_bots_by_short_addresses() {
        let root = std::env::temp_dir().join(format!("codync-recipient-{}", uuid::Uuid::new_v4()));
        let start = async |folder: &str| Node::start(&root.join(folder), &Connector::Private).await.unwrap().0;
        let offer = |node: &Node, id: &str| {
            let agent = Agent { id: id.into(), name: id.into(), about: String::new(), kind: AgentKind::Codync };
            node.set_agents([(agent, Reach::App)]);
        };
        // This computer is desk in home and in work; each has a computer called laptop.
        let (home, work) = (start("home").await, start("work").await);
        home.create("desk").unwrap();
        work.create("desk").unwrap();
        for (network, folder, agent) in [(&home, "laptop", "lead"), (&work, "other", "tester")] {
            let laptop = start(folder).await;
            offer(&laptop, agent);
            laptop.join(&network.invite().unwrap(), "laptop").await.unwrap();
            network.peers().await.unwrap();
        }
        let network = Network::default();
        let slot = |id: &str, node: Node| Slot {
            id: id.into(),
            name: id.into(),
            connector: Connector::Private,
            node: Arc::new(node),
        };
        network.slots.locked().extend([slot("home", home), slot("work", work)]);

        let there = |name: &str| match network.recipient(name).unwrap() {
            Recipient::There(t) => format!("{}.{}", t.address, t.network),
            Recipient::Here(bot) => format!("here: {bot}"),
        };
        let refused = network.recipient("lead@laptop").err().unwrap().to_string();
        assert!(refused.contains("lead@laptop.home and lead@laptop.work"), "{refused}");
        assert_eq!(there("lead@laptop.home"), "lead@laptop.home");
        assert_eq!(there("tester"), "tester@laptop.work", "only work offers it");
        assert_eq!(there("reviewer@desk.work"), "here: reviewer@desk.work", "desk is this computer");
        assert_eq!(there("nobody"), "here: nobody", "no network offers it");
        for slot in network.slots() {
            slot.node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saved_peer_and_advertise_addrs_wire_into_node_options() {
        let mut saved = saved::Saved::new("network".into(), "home".into(), Connector::Private);
        saved.peer_overrides.insert("mini".into(), vec!["100.65.200.80".into(), "mini.tail.ts.net:5555".into()]);
        saved.advertised_addrs = vec!["100.64.0.9".into(), "203.0.113.5:41641".into()];
        let env_base = codync_network::NodeOptions {
            peer_addrs: codync_network::parse_peer_addrs("mini=100.65.200.81,desk=100.65.200.82:41641"),
            advertise_addrs: codync_network::parse_advertise_addrs("100.64.0.8"),
        };
        let opts = merge_node_options(env_base, &saved);
        let mini_hints = opts.peer_addrs.get("mini").expect("mini peer hints");
        assert!(mini_hints.iter().any(|h| h.host == "100.65.200.81" && h.port.is_none()));
        assert!(mini_hints.iter().any(|h| h.host == "100.65.200.80" && h.port.is_none()));
        assert!(mini_hints.iter().any(|h| h.host == "mini.tail.ts.net" && h.port == Some(5555)));
        assert!(opts.peer_addrs.get("desk").is_some_and(|h| h.len() == 1 && h[0].host == "100.65.200.82"));
        assert!(opts.advertise_addrs.contains(&codync_network::AdvertiseAddr::Ip("100.64.0.8".parse().unwrap())));
        assert!(opts.advertise_addrs.contains(&codync_network::AdvertiseAddr::Ip("100.64.0.9".parse().unwrap())));
        assert!(
            opts.advertise_addrs.contains(&codync_network::AdvertiseAddr::Socket("203.0.113.5:41641".parse().unwrap()))
        );
        let _ = node_options_for(&saved);
    }
}
