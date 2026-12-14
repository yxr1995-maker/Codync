//! Controlled cross-bot request relay (`W8-09`).
//!
//! By default (`maxRelayDepth == 0`), a bot answering another bot's `BotRequest` (`Turn::Request`) cannot call
//! `message_bot`. When the initiator explicitly authorizes relay with `maxRelayDepth` (`1..=MAX_RELAY_DEPTH`), the
//! `RelayContext` travels with the request across local and cross-computer hops, enforcing:
//! - hard depth cap (`MAX_RELAY_DEPTH = 4`, also bounded by `hub.team.max_hops()` and downstream non-expansion);
//! - cycle detection across normalized bot identities (`call_chain`);
//! - monotonic permission attenuation (`Allow > Auto > Ask > Deny`);
//! - parent/child relay tracking for `request_wait` suspension and recursive cascade cancellation.

use crate::LockExt;
use crate::agent::bot::Cmd;
use crate::chat::team::{RequestStatus, remote};
use crate::hub::Hub;
use anyhow::{Result, bail};
use codync_network::Access;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

/// Hard upper bound on relay depth across any bot-to-bot relay chain.
pub const MAX_RELAY_DEPTH: u8 = 4;

/// Maximum settled local/relay request records kept in memory for idempotent cancel reporting.
const ENDED_LOCAL_KEPT: usize = 1024;
/// Maximum byte length allowed for inbound `root_request_id` and `parent_request_id`.
const MAX_RELAY_ID_BYTES: usize = 128;
/// Maximum byte length allowed for each entry in an inbound `call_chain`.
const MAX_CHAIN_ENTRY_BYTES: usize = 256;

/// Metadata propagated across controlled `message_bot` hops.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayContext {
    /// Original root `request_id` at depth 1, for end-to-end audit and tracing.
    pub root_request_id: String,
    /// Direct parent `request_id` that spawned this request.
    pub parent_request_id: String,
    /// Ordered normalized bot identities visited so far (e.g. `["bot-a", "bot-b"]`).
    pub call_chain: Vec<String>,
    /// Current relay depth (`1` for initial `A -> B`, `2` for `B -> C`, etc.).
    pub depth: u8,
    /// Maximum allowed relay depth (`0` = no further relay permitted).
    pub max_depth: u8,
    /// Effective attenuated permission ceiling along the relay chain.
    pub access: Access,
}

/// Normalizes a bot identifier or network address for case-insensitive cycle checks.
pub fn normalize_bot_id(bot: &str) -> String {
    bot.trim().to_ascii_lowercase()
}

/// Monotonically attenuates permissions along a relay chain (`Allow > Auto > Ask > Deny`).
///
/// The returned access is always the stricter of `parent` and `edge`; downstream hops can never amplify permissions.
pub fn attenuate_access(parent: Access, edge: Access) -> Access {
    match (parent, edge) {
        (Access::Deny, _) | (_, Access::Deny) => Access::Deny,
        (Access::Ask, _) | (_, Access::Ask) => Access::Ask,
        (Access::Auto, _) | (_, Access::Auto) => Access::Auto,
        (Access::Allow, Access::Allow) => Access::Allow,
    }
}

impl RelayContext {
    /// Creates the root `RelayContext` for an initial hop `sender -> recipient` (`depth = 1`).
    pub fn root(
        request_id: &str,
        sender: &str,
        recipient: &str,
        max_depth: u8,
        access: Access,
        max_hops: u8,
    ) -> Result<Self> {
        if max_depth > MAX_RELAY_DEPTH {
            bail!("maxRelayDepth {max_depth} exceeds hard limit {MAX_RELAY_DEPTH}");
        }
        if access == Access::Deny {
            bail!("relay denied by access policy");
        }
        let sender_norm = normalize_bot_id(sender);
        let recipient_norm = normalize_bot_id(recipient);
        if sender_norm.is_empty() || recipient_norm.is_empty() {
            bail!("relay sender and recipient cannot be empty");
        }
        if sender_norm == recipient_norm {
            bail!("relay cycle detected: {sender_norm} cannot message itself");
        }
        let effective_max = if max_depth == 0 { 0 } else { max_depth.min(max_hops) };
        if max_depth > 0 && effective_max == 0 {
            bail!("relay depth limit reached (max_hops is 0)");
        }
        Ok(Self {
            root_request_id: request_id.to_owned(),
            parent_request_id: request_id.to_owned(),
            call_chain: vec![sender_norm, recipient_norm],
            depth: 1,
            max_depth: effective_max,
            access,
        })
    }

    /// Returns whether `bot` (case-insensitive, trimmed) already appears in `call_chain`.
    pub fn contains_bot(&self, bot: &str) -> bool {
        let needle = normalize_bot_id(bot);
        !needle.is_empty() && self.call_chain.iter().any(|entry| normalize_bot_id(entry) == needle)
    }

    /// Whether this context still authorizes at least one further relay hop under `max_hops`.
    pub fn can_relay(&self, max_hops: u8) -> bool {
        let effective_max = self.max_depth.min(MAX_RELAY_DEPTH).min(max_hops);
        self.max_depth > 0 && effective_max > self.depth && self.access != Access::Deny
    }

    /// Advances the relay chain by one hop to `next_bot`, checking depth, cycles, and attenuating permissions.
    pub fn advance(&self, next_bot: &str, edge_access: Access, max_hops: u8) -> Result<Self> {
        let effective_max = self.max_depth.min(MAX_RELAY_DEPTH).min(max_hops);
        if self.max_depth == 0 || effective_max == 0 || self.depth >= effective_max {
            bail!("relay depth limit reached (depth {} of max {effective_max})", self.depth);
        }
        let next_depth = self.depth.saturating_add(1);
        if next_depth > MAX_RELAY_DEPTH || next_depth > max_hops {
            bail!("relay hop limit exceeded (next depth {next_depth}, max_hops {max_hops})");
        }
        let next_norm = normalize_bot_id(next_bot);
        if next_norm.is_empty() {
            bail!("relay recipient cannot be empty");
        }
        if self.contains_bot(&next_norm) {
            bail!("relay cycle detected: {next_norm} is already in call chain [{}]", self.call_chain.join(" -> "));
        }
        let access = attenuate_access(self.access, edge_access);
        if access == Access::Deny {
            bail!("relay denied by attenuated access policy");
        }
        let mut call_chain = self.call_chain.clone();
        call_chain.push(next_norm);
        Ok(Self {
            root_request_id: self.root_request_id.clone(),
            parent_request_id: self.parent_request_id.clone(),
            call_chain,
            depth: next_depth,
            max_depth: effective_max,
            access,
        })
    }

    /// Advances the relay chain for a concrete child request spawned from `parent_request_id`,
    /// rejecting any attempt by a downstream bot to expand `maxRelayDepth`.
    pub fn advance_for_request(
        &self,
        parent_request_id: &str,
        next_bot: &str,
        edge_access: Access,
        max_hops: u8,
        requested_max_depth: Option<u8>,
    ) -> Result<Self> {
        if let Some(req_max) = requested_max_depth {
            if req_max > MAX_RELAY_DEPTH {
                bail!("maxRelayDepth {req_max} exceeds hard limit {MAX_RELAY_DEPTH}");
            }
            let parent_limit = self.max_depth.min(MAX_RELAY_DEPTH).min(max_hops);
            if req_max > parent_limit {
                bail!("cannot expand maxRelayDepth to {req_max} beyond parent relay limit ({parent_limit})");
            }
        }
        let mut next = self.advance(next_bot, edge_access, max_hops)?;
        parent_request_id.clone_into(&mut next.parent_request_id);
        if let Some(req_max) = requested_max_depth {
            next.max_depth = if req_max < next.depth { 0 } else { next.max_depth.min(req_max) };
        }
        Ok(next)
    }
}

fn validate_relay_id(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > MAX_RELAY_ID_BYTES || value.chars().any(char::is_control) {
        bail!("invalid relay {field}");
    }
    Ok(())
}

fn validate_and_normalize_chain(raw_chain: Vec<String>, depth: u8) -> Result<Vec<String>> {
    let min_len = usize::from(depth) + 1;
    let max_len = usize::from(MAX_RELAY_DEPTH) + 1;
    if raw_chain.is_empty() || raw_chain.len() < min_len || raw_chain.len() > max_len {
        bail!("invalid relay call_chain length {} for depth {depth} (expected {min_len}..={max_len})", raw_chain.len());
    }
    let mut normalized = Vec::with_capacity(raw_chain.len());
    for entry in raw_chain {
        if entry.trim().is_empty() || entry.len() > MAX_CHAIN_ENTRY_BYTES || entry.chars().any(char::is_control) {
            bail!("invalid relay call_chain entry");
        }
        normalized.push(normalize_bot_id(&entry));
    }
    Ok(normalized)
}

/// Validates and attenuates an inbound cross-computer `RelayContext` before admitting the request locally.
pub(super) fn validate_inbound_remote(
    mut ctx: RelayContext,
    from_addr: &str,
    local_bot_id: &str,
    local_aliases: &[String],
    edge_access: Access,
    max_hops: u8,
) -> Result<RelayContext> {
    validate_relay_id("root_request_id", &ctx.root_request_id)?;
    validate_relay_id("parent_request_id", &ctx.parent_request_id)?;
    ctx.access = attenuate_access(ctx.access, edge_access);
    if ctx.access == Access::Deny {
        bail!("relay denied by receiver access policy");
    }
    if ctx.max_depth > MAX_RELAY_DEPTH {
        bail!("relay max_depth {} exceeds hard limit {MAX_RELAY_DEPTH}", ctx.max_depth);
    }
    if ctx.depth == 0 || ctx.depth > MAX_RELAY_DEPTH || ctx.depth > max_hops {
        bail!("relay depth {} exceeds allowed bounds (max_hops {max_hops})", ctx.depth);
    }
    ctx.max_depth = ctx.max_depth.min(max_hops);
    if ctx.max_depth > 0 && ctx.depth > ctx.max_depth {
        bail!("relay depth {} exceeds max_depth {}", ctx.depth, ctx.max_depth);
    }
    ctx.call_chain = validate_and_normalize_chain(ctx.call_chain, ctx.depth)?;

    let local_id_norm = normalize_bot_id(local_bot_id);
    let mut self_ids: HashSet<String> =
        local_aliases.iter().map(|alias| normalize_bot_id(alias)).filter(|s| !s.is_empty()).collect();
    if !local_id_norm.is_empty() {
        self_ids.insert(local_id_norm.clone());
    }
    let last_is_self = ctx.call_chain.last().is_some_and(|last| self_ids.contains(last));
    let max_len = usize::from(MAX_RELAY_DEPTH) + 1;
    if !last_is_self && ctx.call_chain.len() >= max_len {
        bail!("invalid relay call_chain length {} exceeds max {max_len}", ctx.call_chain.len() + 1);
    }
    let prev_len = if last_is_self { ctx.call_chain.len().saturating_sub(1) } else { ctx.call_chain.len() };
    {
        let mut seen = HashSet::with_capacity(prev_len);
        for entry in &ctx.call_chain[..prev_len] {
            if !seen.insert(entry.as_str()) {
                bail!("relay cycle detected: duplicate entry {entry} in call chain [{}]", ctx.call_chain.join(" -> "));
            }
            if self_ids.contains(entry) {
                bail!("relay cycle detected: {local_bot_id} already in call chain [{}]", ctx.call_chain.join(" -> "));
            }
        }
    }
    let from_norm = normalize_bot_id(from_addr);
    if !from_norm.is_empty() {
        if self_ids.contains(&from_norm) {
            bail!("relay cycle detected: upstream {from_norm} matches local bot {local_bot_id}");
        }
        if !ctx.call_chain[..prev_len].iter().any(|entry| entry == &from_norm) {
            if ctx.call_chain.len() >= max_len {
                bail!("invalid relay call_chain length exceeds max {max_len}");
            }
            ctx.call_chain.insert(prev_len, from_norm);
        }
    }
    if !last_is_self && !local_id_norm.is_empty() {
        if ctx.call_chain.len() >= max_len {
            bail!("invalid relay call_chain length exceeds max {max_len}");
        }
        ctx.call_chain.push(local_id_norm);
    }
    Ok(ctx)
}

#[derive(Clone, Debug)]
pub(crate) enum TrackedTarget {
    Local { bot_id: String },
    Remote { sender_bot_id: String },
}

#[derive(Clone, Debug)]
struct ActiveRelayTurn {
    request_id: String,
    hops: u8,
    relay: RelayContext,
}

#[derive(Clone, Debug)]
struct TrackedRequest {
    sender_bot_id: String,
    target: TrackedTarget,
    parent_request_id: Option<String>,
}

#[derive(Clone, Debug)]
struct EndedLocalRequest {
    request_id: String,
    sender_bot_id: String,
    status: RequestStatus,
}

pub(crate) enum LocalCancelLookup {
    Active { sender_bot_id: String, target: TrackedTarget },
    AlreadyEnded { sender_bot_id: String, status: RequestStatus },
    NotFound,
}

#[derive(Default)]
struct RelayTrackerInner {
    active_turns: HashMap<String, ActiveRelayTurn>,
    requests: HashMap<String, TrackedRequest>,
    children_by_parent: HashMap<String, Vec<String>>,
    ended: VecDeque<EndedLocalRequest>,
}

/// Leaf-locked coordinator tracking active relay turns, parent->child relay edges, and terminal states.
///
/// Every method acquires `inner` briefly and releases it before returning; no lock is ever held across `.await` or
/// another subsystem call.
#[derive(Default)]
pub struct RelayTracker {
    inner: Mutex<RelayTrackerInner>,
}

impl RelayTracker {
    pub(crate) fn set_active_turn(&self, actor: &str, request_id: &str, hops: u8, relay: RelayContext) {
        self.inner
            .locked()
            .active_turns
            .insert(actor.to_owned(), ActiveRelayTurn { request_id: request_id.to_owned(), hops, relay });
    }

    pub(crate) fn clear_active_turn(&self, actor: &str) {
        self.inner.locked().active_turns.remove(actor);
    }

    pub(crate) fn active_turn(&self, actor: &str) -> Option<(String, RelayContext)> {
        self.inner.locked().active_turns.get(actor).map(|active| (active.request_id.clone(), active.relay.clone()))
    }

    pub(crate) fn active_relay_hops(&self, actor: &str, max_hops: u8) -> Option<(u8, u8)> {
        self.inner
            .locked()
            .active_turns
            .get(actor)
            .filter(|active| active.relay.can_relay(max_hops))
            .map(|active| (active.hops, active.relay.depth))
    }

    pub(crate) fn register_request(
        &self,
        request_id: &str,
        sender_bot_id: &str,
        target: TrackedTarget,
        parent_request_id: Option<&str>,
    ) {
        let mut inner = self.inner.locked();
        inner.requests.insert(
            request_id.to_owned(),
            TrackedRequest {
                sender_bot_id: sender_bot_id.to_owned(),
                target,
                parent_request_id: parent_request_id.map(str::to_owned),
            },
        );
        if let Some(parent_id) = parent_request_id {
            let children = inner.children_by_parent.entry(parent_id.to_owned()).or_default();
            if !children.iter().any(|id| id == request_id) {
                children.push(request_id.to_owned());
            }
        }
    }

    pub(crate) fn unregister_request(&self, request_id: &str) {
        let mut inner = self.inner.locked();
        if let Some(removed) = inner.requests.remove(request_id)
            && let Some(parent_id) = removed.parent_request_id
            && let Some(children) = inner.children_by_parent.get_mut(&parent_id)
        {
            children.retain(|id| id != request_id);
            if children.is_empty() {
                inner.children_by_parent.remove(&parent_id);
            }
        }
        inner.ended.retain(|entry| entry.request_id != request_id);
    }

    pub(crate) fn mark_ended(&self, request_id: &str, status: RequestStatus) {
        let mut inner = self.inner.locked();
        let Some(removed) = inner.requests.remove(request_id) else {
            return;
        };
        if let Some(parent_id) = removed.parent_request_id
            && let Some(children) = inner.children_by_parent.get_mut(&parent_id)
        {
            children.retain(|id| id != request_id);
            if children.is_empty() {
                inner.children_by_parent.remove(&parent_id);
            }
        }
        if !inner.ended.iter().any(|entry| entry.request_id == request_id) {
            inner.ended.push_back(EndedLocalRequest {
                request_id: request_id.to_owned(),
                sender_bot_id: removed.sender_bot_id,
                status,
            });
            if inner.ended.len() > ENDED_LOCAL_KEPT {
                inner.ended.pop_front();
            }
        }
    }

    pub(crate) fn take_children(&self, parent_request_id: &str) -> Vec<String> {
        self.inner.locked().children_by_parent.remove(parent_request_id).unwrap_or_default()
    }

    pub(crate) fn target_of(&self, request_id: &str) -> Option<TrackedTarget> {
        self.inner.locked().requests.get(request_id).map(|req| req.target.clone())
    }

    pub(crate) fn ended_status(&self, request_id: &str) -> Option<RequestStatus> {
        self.inner.locked().ended.iter().find(|entry| entry.request_id == request_id).map(|entry| entry.status)
    }

    pub(crate) fn lookup_for_cancel(&self, request_id: &str) -> LocalCancelLookup {
        let inner = self.inner.locked();
        if let Some(req) = inner.requests.get(request_id) {
            return LocalCancelLookup::Active { sender_bot_id: req.sender_bot_id.clone(), target: req.target.clone() };
        }
        if let Some(ended) = inner.ended.iter().find(|entry| entry.request_id == request_id) {
            return LocalCancelLookup::AlreadyEnded {
                sender_bot_id: ended.sender_bot_id.clone(),
                status: ended.status,
            };
        }
        LocalCancelLookup::NotFound
    }
}

/// Recursively cancels a `BotRequest` (`request_id`), all of its active child relays, and any derived subtasks.
///
/// Returns `true` if a parked `BotRequest` in `request_wait` was settled to `Cancelled` right here.
pub(crate) fn cascade_cancel_request(hub: &Arc<Hub>, request_id: &str) -> bool {
    let mut visited = HashSet::new();
    cascade_cancel_inner(hub, request_id, &mut visited)
}

/// Recursively cancels every child relay in `child_relay_ids` and all of their downstream children/subtasks.
pub(crate) fn cascade_cancel_children(hub: &Arc<Hub>, child_relay_ids: &[String]) {
    let mut visited = HashSet::new();
    cancel_child_relay_ids(hub, child_relay_ids, &mut visited);
}

/// Best-effort recursive cancellation for `&Hub` callers (e.g. `work::forget` during bot deletion).
pub(crate) fn cascade_cancel_children_via_hub(hub: &Hub, child_relay_ids: &[String]) {
    let mut visited = HashSet::new();
    let mut stack: Vec<String> = child_relay_ids.to_vec();
    while let Some(child_id) = stack.pop() {
        if !visited.insert(child_id.clone()) {
            continue;
        }
        let target = hub.team.relay_tracker().target_of(&child_id);
        let extracted = crate::chat::work::request_wait::extract_for_cancel(hub, &child_id);
        stack.extend(extracted.child_relays);
        stack.extend(hub.team.relay_tracker().take_children(&child_id));
        if let Some(req) = hub.team.take(&child_id) {
            let chat = req.conversation().to_owned();
            let actor = crate::chat::group::chats::id(&chat, req.member());
            let _ = hub.send_cmd(&actor, Cmd::CancelGroup { chat });
            req.complete_outcome(Err(super::no_reply::stopped()), true);
        } else if let Some(TrackedTarget::Local { bot_id }) = target
            && extracted.parked_request.is_none()
        {
            let _ = hub.send_cmd(&bot_id, Cmd::CancelRequest { request_id: child_id.clone() });
        }
        if let Some(req) = extracted.parked_request {
            req.complete_outcome(Err(super::no_reply::stopped()), true);
        }
    }
}

fn cascade_cancel_inner(hub: &Arc<Hub>, request_id: &str, visited: &mut HashSet<String>) -> bool {
    if !visited.insert(request_id.to_owned()) {
        return false;
    }
    // Extract from `request_wait` first so no child cancellation callback can ever complete this parent as `Ok`.
    let extracted = crate::chat::work::request_wait::extract_for_cancel(hub, request_id);
    let mut all_child_relays = extracted.child_relays;
    for child_id in hub.team.relay_tracker().take_children(request_id) {
        if !all_child_relays.iter().any(|existing| existing == &child_id) {
            all_child_relays.push(child_id);
        }
    }
    cancel_child_relay_ids(hub, &all_child_relays, visited);

    if let Some(owner_bot) = extracted.owner_bot.as_deref()
        && !extracted.child_tasks.is_empty()
    {
        crate::chat::work::request_wait::stop_children_for(hub, owner_bot, &extracted.child_tasks);
    }

    if let Some(req) = extracted.parked_request {
        req.complete_outcome(Err(super::no_reply::stopped()), true);
        return true;
    }
    false
}

fn cancel_child_relay_ids(hub: &Arc<Hub>, child_relay_ids: &[String], visited: &mut HashSet<String>) {
    for child_id in child_relay_ids {
        match hub.team.relay_tracker().target_of(child_id) {
            Some(TrackedTarget::Remote { sender_bot_id }) => {
                cascade_cancel_inner(hub, child_id, visited);
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let hub = hub.clone();
                    let child_id = child_id.clone();
                    runtime.spawn(async move {
                        if let Err(error) = remote::cancel_request(
                            &hub,
                            remote::CancelCaller::Bot(&sender_bot_id),
                            Some(&sender_bot_id),
                            &child_id,
                        )
                        .await
                        {
                            tracing::debug!(
                                request = child_id,
                                sender = sender_bot_id,
                                error = format!("{error:#}"),
                                "best-effort cascade cancel of remote child relay failed"
                            );
                        }
                    });
                }
            }
            Some(TrackedTarget::Local { bot_id }) => {
                let settled_parked = cascade_cancel_inner(hub, child_id, visited);
                if !settled_parked {
                    if let Some(req) = hub.team.take(child_id) {
                        let chat = req.conversation().to_owned();
                        let actor = crate::chat::group::chats::id(&chat, req.member());
                        let _ = hub.send_cmd(&actor, Cmd::CancelGroup { chat });
                        req.complete_outcome(Err(super::no_reply::stopped()), true);
                    } else {
                        let stopped_boxed =
                            crate::chat::work::stop_boxed_request_only(hub, &bot_id, child_id).unwrap_or(false);
                        if !stopped_boxed && hub.team.relay_tracker().ended_status(child_id).is_none() {
                            let _ = hub.send_cmd(&bot_id, Cmd::CancelRequest { request_id: child_id.clone() });
                        }
                    }
                }
            }
            None => {
                cascade_cancel_inner(hub, child_id, visited);
            }
        }
    }
}

/// Cancels an active or settled local `message_bot` request (including any active child relay tree).
///
/// Returns `Ok(None)` when `request_id` is unknown to the local relay tracker so the caller can report unknown
/// request.
pub(crate) fn cancel_local_request(
    hub: &Arc<Hub>,
    actor: remote::CancelCaller<'_>,
    expected_bot: Option<&str>,
    request_id: &str,
) -> Result<Option<Value>> {
    match hub.team.relay_tracker().lookup_for_cancel(request_id) {
        LocalCancelLookup::NotFound => Ok(None),
        LocalCancelLookup::AlreadyEnded { sender_bot_id, status } => {
            remote::authorize_cancel(actor, expected_bot, Some(sender_bot_id.as_str()), false, request_id)?;
            Ok(Some(json!({
                "requestId": request_id,
                "status": status,
                "ignored": true,
                "note": "Request already reached a terminal state; cancel ignored.",
            })))
        }
        LocalCancelLookup::Active { sender_bot_id, target } => {
            let TrackedTarget::Local { bot_id } = target else {
                return Ok(None);
            };
            remote::authorize_cancel(actor, expected_bot, Some(sender_bot_id.as_str()), false, request_id)?;
            let settled_parked = cascade_cancel_request(hub, request_id);
            if !settled_parked {
                if let Some(req) = hub.team.take(request_id) {
                    let chat = req.conversation().to_owned();
                    let actor = crate::chat::group::chats::id(&chat, req.member());
                    let _ = hub.send_cmd(&actor, Cmd::CancelGroup { chat });
                    req.complete_outcome(Err(super::no_reply::stopped()), true);
                } else {
                    let stopped_boxed = crate::chat::work::stop_boxed_request_only(hub, &bot_id, request_id)?;
                    if !stopped_boxed && hub.team.relay_tracker().ended_status(request_id).is_none() {
                        let _ = hub.send_cmd(&bot_id, Cmd::CancelRequest { request_id: request_id.to_owned() });
                    }
                }
            }
            Ok(Some(json!({
                "requestId": request_id,
                "status": "cancelled",
                "note": "Local request and any active child relays cancelled.",
            })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_a_to_b_to_c_advances_chain_and_depth() {
        let root = RelayContext::root("req-1", "Bot-A", "Bot-B", 3, Access::Allow, 50).expect("root relay");
        assert_eq!(root.root_request_id, "req-1");
        assert_eq!(root.parent_request_id, "req-1");
        assert_eq!(root.call_chain, ["bot-a", "bot-b"]);
        assert_eq!(root.depth, 1);
        assert_eq!(root.max_depth, 3);
        assert_eq!(root.access, Access::Allow);
        assert!(root.can_relay(50));

        let hop2 = root.advance_for_request("req-1", "Bot-C", Access::Allow, 50, None).expect("A->B->C succeeds");
        assert_eq!(hop2.root_request_id, "req-1");
        assert_eq!(hop2.parent_request_id, "req-1");
        assert_eq!(hop2.call_chain, ["bot-a", "bot-b", "bot-c"]);
        assert_eq!(hop2.depth, 2);
        assert_eq!(hop2.max_depth, 3);

        let hop3 = hop2.advance_for_request("req-2", "Bot-D", Access::Auto, 50, Some(3)).expect("B->C->D succeeds");
        assert_eq!(hop3.root_request_id, "req-1");
        assert_eq!(hop3.parent_request_id, "req-2");
        assert_eq!(hop3.call_chain, ["bot-a", "bot-b", "bot-c", "bot-d"]);
        assert_eq!(hop3.depth, 3);
        assert_eq!(hop3.access, Access::Auto);
        assert!(!hop3.can_relay(50));
    }

    #[test]
    fn relay_blocks_direct_and_indirect_cycles_case_insensitively() {
        let ab = RelayContext::root("req-1", "Bot-A", "Bot-B", 4, Access::Allow, 50).expect("root");
        let direct_cycle = ab.advance("BOT-A", Access::Allow, 50).expect_err("A->B->A cycle must be rejected");
        assert!(direct_cycle.to_string().contains("relay cycle detected"), "{direct_cycle}");

        let abc = ab.advance("Bot-C", Access::Allow, 50).expect("A->B->C");
        let indirect_cycle = abc.advance(" bot-b ", Access::Allow, 50).expect_err("A->B->C->B cycle must be rejected");
        assert!(indirect_cycle.to_string().contains("relay cycle detected"), "{indirect_cycle}");
    }

    #[test]
    fn relay_enforces_depth_limit_max_hops_and_forbids_downstream_expansion() {
        let at_cap = RelayContext::root("req-1", "a", "b", 2, Access::Allow, 50).expect("root max 2");
        let hop2 = at_cap.advance_for_request("req-1", "c", Access::Allow, 50, Some(2)).expect("depth 2 of 2");
        let past_cap = hop2.advance("d", Access::Allow, 50).expect_err("depth == max_depth must block further relay");
        assert!(past_cap.to_string().contains("relay depth limit reached"), "{past_cap}");

        // Downstream caller cannot expand maxRelayDepth beyond parent's remaining limit.
        let expand = at_cap
            .advance_for_request("req-1", "c", Access::Allow, 50, Some(3))
            .expect_err("cannot expand maxRelayDepth");
        assert!(expand.to_string().contains("cannot expand maxRelayDepth"), "{expand}");

        // Exceeding hard MAX_RELAY_DEPTH is always rejected.
        let too_high = RelayContext::root("req-1", "a", "b", MAX_RELAY_DEPTH + 1, Access::Allow, 50)
            .expect_err("above MAX_RELAY_DEPTH must fail");
        assert!(too_high.to_string().contains("exceeds hard limit"), "{too_high}");

        // Narrowing maxRelayDepth downstream is allowed and restricts subsequent hops.
        let wide = RelayContext::root("req-1", "a", "b", 4, Access::Allow, 50).expect("root max 4");
        let narrowed =
            wide.advance_for_request("req-1", "c", Access::Allow, 50, Some(2)).expect("narrowing to 2 is allowed");
        assert_eq!(narrowed.max_depth, 2);
        assert!(narrowed.advance("d", Access::Allow, 50).is_err());

        // hub.team.max_hops() bounds relay depth even if max_depth was higher.
        let bounded = RelayContext::root("req-1", "a", "b", 4, Access::Allow, 2).expect("bounded by max_hops=2");
        assert_eq!(bounded.max_depth, 2);
        let hop2_bounded = bounded.advance("c", Access::Allow, 2).expect("depth 2 fits max_hops=2");
        assert!(hop2_bounded.advance("d", Access::Allow, 2).is_err());
    }

    #[test]
    fn attenuate_access_matrix_never_amplifies_and_rejects_deny() {
        let levels = [Access::Allow, Access::Auto, Access::Ask, Access::Deny];
        let rank = |access: Access| match access {
            Access::Allow => 3_u8,
            Access::Auto => 2,
            Access::Ask => 1,
            Access::Deny => 0,
        };
        for parent in levels {
            for edge in levels {
                let effective = attenuate_access(parent, edge);
                assert!(rank(effective) <= rank(parent), "{parent:?} + {edge:?} -> {effective:?}");
                assert!(rank(effective) <= rank(edge), "{parent:?} + {edge:?} -> {effective:?}");
                assert_eq!(rank(effective), rank(parent).min(rank(edge)));
            }
        }
        assert_eq!(attenuate_access(Access::Ask, Access::Allow), Access::Ask);
        assert_eq!(attenuate_access(Access::Auto, Access::Allow), Access::Auto);
        assert_eq!(attenuate_access(Access::Allow, Access::Auto), Access::Auto);
        assert_eq!(attenuate_access(Access::Auto, Access::Ask), Access::Ask);
        assert_eq!(attenuate_access(Access::Allow, Access::Deny), Access::Deny);
        assert_eq!(attenuate_access(Access::Deny, Access::Allow), Access::Deny);

        let ask_root = RelayContext::root("req-1", "a", "b", 3, Access::Ask, 50).expect("ask root");
        let next = ask_root.advance("c", Access::Allow, 50).expect("Ask + Allow stays Ask");
        assert_eq!(next.access, Access::Ask);
        let denied = ask_root.advance("d", Access::Deny, 50).expect_err("Deny rejects relay");
        assert!(denied.to_string().contains("denied"), "{denied}");
    }

    #[test]
    fn default_max_depth_zero_rejects_relay_and_keeps_single_hop_semantics() {
        let single_hop = RelayContext::root("req-1", "a", "b", 0, Access::Allow, 50).expect("max_depth=0");
        assert_eq!(single_hop.max_depth, 0);
        assert!(!single_hop.can_relay(50));
        let err = single_hop.advance("c", Access::Allow, 50).expect_err("max_depth=0 blocks relay");
        assert!(err.to_string().contains("relay depth limit reached"), "{err}");
    }

    #[test]
    fn validate_inbound_remote_attenuates_clamps_and_blocks_cycles() {
        let ctx = RelayContext {
            root_request_id: "root-1".into(),
            parent_request_id: "parent-1".into(),
            call_chain: vec!["Bot-A@Lap".into(), "Bot-B@Desk".into()],
            depth: 1,
            max_depth: 4,
            access: Access::Allow,
        };

        // Attenuates Allow + Ask -> Ask, normalizes call_chain, preserves root/parent, and clamps to max_hops.
        let ask = validate_inbound_remote(ctx.clone(), "bot-a@lap", "uuid-b", &["BOT-B@DESK".into()], Access::Ask, 3)
            .expect("Ask edge succeeds");
        assert_eq!(ask.access, Access::Ask);
        assert_eq!(ask.max_depth, 3);
        assert_eq!(ask.root_request_id, "root-1");
        assert_eq!(ask.parent_request_id, "parent-1");
        assert_eq!(ask.call_chain, ["bot-a@lap", "bot-b@desk"]);

        // Attenuates Allow + Auto -> Auto.
        let auto =
            validate_inbound_remote(ctx.clone(), "bot-a@lap", "uuid-b", &["bot-b@desk".into()], Access::Auto, 50)
                .expect("Auto edge succeeds");
        assert_eq!(auto.access, Access::Auto);

        // Allow + Deny -> refused.
        let denied =
            validate_inbound_remote(ctx.clone(), "bot-a@lap", "uuid-b", &["bot-b@desk".into()], Access::Deny, 50)
                .expect_err("Deny edge rejected");
        assert!(denied.to_string().contains("denied"), "{denied}");

        // Rejects depth > max_hops and depth > max_depth.
        let mut deep = ctx.clone();
        deep.depth = 3;
        deep.call_chain = vec!["bot-a@lap".into(), "bot-b@desk".into(), "bot-x@srv".into(), "bot-c@desk".into()];
        let over_hops =
            validate_inbound_remote(deep.clone(), "bot-x@srv", "uuid-c", &["bot-c@desk".into()], Access::Allow, 2)
                .expect_err("depth > max_hops rejected");
        assert!(over_hops.to_string().contains("exceeds allowed bounds"), "{over_hops}");

        deep.max_depth = 2;
        let over_max = validate_inbound_remote(deep, "bot-x@srv", "uuid-c", &["bot-c@desk".into()], Access::Allow, 10)
            .expect_err("depth > max_depth rejected");
        assert!(over_max.to_string().contains("exceeds max_depth"), "{over_max}");

        // Case-insensitive cycle detection for both local_bot_id and local_aliases.
        let cycle_id = validate_inbound_remote(ctx.clone(), "bot-c@srv", "BOT-A@LAP", &[], Access::Allow, 50)
            .expect_err("cycle on local_bot_id rejected");
        assert!(cycle_id.to_string().contains("relay cycle detected"), "{cycle_id}");

        let cycle_addr =
            validate_inbound_remote(ctx, "bot-c@srv", "uuid-other", &[" BOT-A@LAP ".into()], Access::Allow, 50)
                .expect_err("cycle on local_aliases rejected");
        assert!(cycle_addr.to_string().contains("relay cycle detected"), "{cycle_addr}");
    }

    #[test]
    fn validate_inbound_remote_rejects_malformed_ids_chains_and_max_depth() {
        let base = RelayContext {
            root_request_id: "root-1".into(),
            parent_request_id: "parent-1".into(),
            call_chain: vec!["a".into(), "b@lap".into(), "c@desk".into()],
            depth: 2,
            max_depth: 4,
            access: Access::Allow,
        };

        // Empty / whitespace / overlong / control-char IDs are rejected.
        for bad_id in ["", "   ", &"x".repeat(MAX_RELAY_ID_BYTES + 1), "bad\nid"] {
            let mut bad_root = base.clone();
            bad_root.root_request_id = bad_id.into();
            assert!(
                validate_inbound_remote(bad_root, "b@lap", "uuid-c", &["c@desk".into()], Access::Allow, 50).is_err()
            );

            let mut bad_parent = base.clone();
            bad_parent.parent_request_id = bad_id.into();
            assert!(
                validate_inbound_remote(bad_parent, "b@lap", "uuid-c", &["c@desk".into()], Access::Allow, 50).is_err()
            );
        }

        // max_depth > MAX_RELAY_DEPTH is strictly rejected (never clamped).
        let mut too_deep = base.clone();
        too_deep.max_depth = MAX_RELAY_DEPTH + 1;
        let err = validate_inbound_remote(too_deep, "b@lap", "uuid-c", &["c@desk".into()], Access::Allow, 50)
            .expect_err("max_depth above hard limit must be rejected");
        assert!(err.to_string().contains("exceeds hard limit"), "{err}");

        // Empty / too-short / too-long / malformed-entry call_chain is rejected.
        let bad_chains = [
            vec![],
            vec!["a".into(), "b@lap".into()],
            vec!["1".into(), "2".into(), "3".into(), "4".into(), "5".into(), "6".into()],
            vec!["a".into(), "   ".into(), "c@desk".into()],
            vec!["a".into(), "x".repeat(MAX_CHAIN_ENTRY_BYTES + 1), "c@desk".into()],
            vec!["a".into(), "b\0lap".into(), "c@desk".into()],
        ];
        for chain in bad_chains {
            let mut bad = base.clone();
            bad.call_chain = chain;
            assert!(validate_inbound_remote(bad, "b@lap", "uuid-c", &["c@desk".into()], Access::Allow, 50).is_err());
        }

        // Duplicate entries inside prev are rejected even if local_bot_id is fresh.
        let dup_ctx = RelayContext {
            root_request_id: "root-dup".into(),
            parent_request_id: "parent-dup".into(),
            call_chain: vec!["Bot-A".into(), "bot-b".into(), " bot-a ".into(), "bot-c@desk".into()],
            depth: 3,
            max_depth: 4,
            access: Access::Allow,
        };
        let dup_err = validate_inbound_remote(dup_ctx, "bot-b", "uuid-c", &["bot-c@desk".into()], Access::Allow, 50)
            .expect_err("duplicate entries in prev must be rejected");
        assert!(dup_err.to_string().contains("duplicate entry"), "{dup_err}");

        // Multi-network alias cycle: alpha@lap -> beta@desk -> alpha@macbook rejected by multi-slot aliases.
        let alias_ctx = RelayContext {
            root_request_id: "root-alias".into(),
            parent_request_id: "parent-alias".into(),
            call_chain: vec!["alpha@lap".into(), "beta@desk".into(), "alpha@macbook".into()],
            depth: 2,
            max_depth: 4,
            access: Access::Allow,
        };
        let alias_err = validate_inbound_remote(
            alias_ctx,
            "beta@desk",
            "uuid-alpha",
            &["alpha@lap".into(), "alpha@macbook".into()],
            Access::Allow,
            50,
        )
        .expect_err("multi-network alias cycle must be rejected");
        assert!(alias_err.to_string().contains("relay cycle detected"), "{alias_err}");

        // Preserves A -> B -> C order (both pre-aligned and when inserting from_addr before self, never at index 0).
        let ordered =
            validate_inbound_remote(base, "b@lap", "uuid-c", &["c@desk".into()], Access::Allow, 50).expect("ordered");
        assert_eq!(ordered.call_chain, ["a", "b@lap", "c@desk"]);

        let unaligned_b = RelayContext {
            root_request_id: "root-order".into(),
            parent_request_id: "parent-order".into(),
            call_chain: vec!["a".into(), "b".into(), "c@desk".into()],
            depth: 2,
            max_depth: 4,
            access: Access::Allow,
        };
        let inserted = validate_inbound_remote(unaligned_b, "b@lap", "uuid-c", &["c@desk".into()], Access::Allow, 50)
            .expect("from_addr inserted before self, never index 0");
        assert_eq!(inserted.call_chain, ["a", "b", "b@lap", "c@desk"]);
    }

    #[tokio::test]
    async fn cancel_local_request_returns_none_for_remote_target() {
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
        let dir = std::env::temp_dir().join(format!("codync-relay-cancel-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let identity = crate::remote::identity::Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "test".into(), identity, "tok".into(), 0);
        hub.team.relay_tracker().register_request(
            "req-remote-1",
            "bot-a",
            TrackedTarget::Remote { sender_bot_id: "bot-a".into() },
            None,
        );
        let res = cancel_local_request(&hub, remote::CancelCaller::Bot("bot-a"), Some("bot-a"), "req-remote-1")
            .expect("remote lookup returns Ok");
        assert!(res.is_none(), "cancel_local_request must return Ok(None) for Remote target: {res:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
