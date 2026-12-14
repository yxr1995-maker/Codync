//! Admission and capacity for bot messages, and the hops each one's chain has taken.

use super::{Back, BotRequest, Starting};
use crate::LockExt;
use crate::analytics::{self, Event};
use anyhow::{Result, bail};
use codync_network::Access;
use serde_json::Map;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use super::hops::{DEFAULT_MAX_HOPS, MAX_MAX_HOPS, MIN_MAX_HOPS};

/// A request refused because its sender has as many waiting to start as its `limits.waitingRequests` allows (the
/// `bot_message_queue_full` event). Only requests that wait to start count: a recipient taking one gives its place
/// back (`MessageLifetime::start`).
#[derive(Clone, Copy, Debug)]
pub struct Full(pub usize);

impl std::fmt::Display for Full {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} of your requests already wait for their recipients to start them, your limit in the bot's settings: send more once some start (each one's reply comes back to you as a turn)",
            self.0
        )
    }
}

impl std::error::Error for Full {}

/// What kind of turn a bot is running for hop counting and re-delegation control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// Bot's own chat turn (or a room/routine turn) with its current chain hop count (`0` for user's own turn).
    Chat(u8),
    /// Turn answering another bot's `BotRequest` (`message_bot` is refused unless an authorized relay is active).
    Request,
}

impl From<u8> for Turn {
    fn from(hops: u8) -> Self {
        Self::Chat(hops)
    }
}

/// Nothing waits on a message, so there is no wait graph: capacity bounds what bots can start, and a chain without the
/// user pauses near the usage limit (`limit`). Hops are counted, not capped (while `max_hops` stays for the network guard).
pub struct Requests(pub(super) Mutex<RequestState>, AtomicU8, pub(super) super::relay::RelayTracker);

impl Default for Requests {
    fn default() -> Self {
        Self(Mutex::default(), AtomicU8::new(DEFAULT_MAX_HOPS), super::relay::RelayTracker::default())
    }
}

#[derive(Default)]
pub(super) struct RequestState {
    /// Bots in a turn, and whether it is a normal chat turn or answering another bot's request.
    pub(super) active: HashMap<String, Turn>,
    /// Bots that last finished a request turn (until they start a chat turn).
    replied: HashSet<String>,
    pub(super) messages: usize,
    pub(super) messages_by_sender: HashMap<String, usize>,
    /// Turns whose chain already paused (`limit`): the user gets one notice per turn.
    paused: HashSet<String>,
    /// The requests this computer's bots were asked and haven't answered, oldest first.
    open: Vec<(BotRequest, bool)>,
}

/// An open request, as the bot asked it sees it.
pub(super) struct Open {
    pub id: String,
    pub conversation: String,
    /// The bot has taken it up.
    pub started: bool,
}

impl Requests {
    /// The handoff limit in force.
    pub fn max_hops(&self) -> u8 {
        self.1.load(Ordering::Acquire)
    }

    /// The user's new limit, clamped to the range it may hold.
    pub fn set_max_hops(&self, limit: u8) {
        self.1.store(limit.clamp(MIN_MAX_HOPS, MAX_MAX_HOPS), Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn reserve_message(&self, from: &str, cap: Option<usize>) -> Result<u8> {
        self.reserve_message_in(from, from, cap)
    }

    /// Takes one of `from`'s places for a message it sends from `turn`'s running turn: its own, or that of a thread of
    /// its that acts as it, past none of `cap` (the sender's `limits.waitingRequests`, when on). The chain's hops so
    /// far are that turn's.
    pub(super) fn reserve_message_in(&self, from: &str, turn: &str, cap: Option<usize>) -> Result<u8> {
        let relay_hops = self.2.active_relay_hops(turn, self.max_hops());
        let mut state = self.0.locked();
        let hops = match (state.active.get(turn), relay_hops) {
            (Some(Turn::Request), Some((prev_hops, depth))) => prev_hops.max(depth).saturating_add(1),
            _ => state.next_hop(turn)?,
        };
        let count = state.messages_by_sender.entry(from.to_owned()).or_default();
        if let Some(cap) = cap.filter(|cap| *count >= *cap) {
            return Err(Full(cap).into());
        }
        *count += 1;
        state.messages += 1;
        Ok(hops)
    }

    /// Takes `from`'s place again for a message the last host process admitted (`restart`): past the limits, which
    /// held when it came in.
    pub(super) fn readmit(&self, from: &str) {
        let mut state = self.0.locked();
        *state.messages_by_sender.entry(from.to_owned()).or_default() += 1;
        state.messages += 1;
    }

    pub(super) fn release_message(&self, from: &str) {
        let mut state = self.0.locked();
        state.messages -= 1;
        if let Some(count) = state.messages_by_sender.get_mut(from) {
            *count -= 1;
            if *count == 0 {
                state.messages_by_sender.remove(from);
            }
        }
    }

    pub fn set_active_relay(&self, actor: &str, request_id: &str, hops: u8, relay: super::relay::RelayContext) {
        self.2.set_active_turn(actor, request_id, hops, relay);
    }

    pub fn active_relay(&self, actor: &str) -> Option<(String, super::relay::RelayContext)> {
        self.2.active_turn(actor)
    }

    pub(crate) fn relay_tracker(&self) -> &super::relay::RelayTracker {
        &self.2
    }

    pub(super) fn mark_request_ended(&self, request_id: &str, status: super::RequestStatus) {
        self.2.mark_ended(request_id, status);
    }

    /// Keeps `request` open until it is answered. `started`: its bot already took it up.
    pub(super) fn push(&self, request: BotRequest, started: bool) {
        self.0.locked().open.push((request, started));
    }

    /// The open requests `bot` was asked, oldest first.
    pub(super) fn open_for(&self, bot: &str) -> Vec<Open> {
        let state = self.0.locked();
        state
            .open
            .iter()
            .filter(|(r, _)| r.member() == bot)
            .map(|(r, started)| Open {
                id: r.lifetime.request_id.clone(),
                conversation: r.conversation.clone(),
                started: *started,
            })
            .collect()
    }

    /// Request `id`'s turn is about to run: what it is asked, its sender's ceiling and the chain's hops. None once it
    /// ended, also when the user stopped it while it started: its turn mustn't run.
    pub fn begin(&self, id: &str) -> Option<(String, Access, u8)> {
        let (starting, asked) = self.mark_started(id)?;
        self.taken_up(id, starting, asked)
    }

    /// Tells the others request `id` was taken up (`starting`), then hands back what it asks, unless a Stop ended it
    /// since it was marked.
    pub(super) fn taken_up(
        &self,
        id: &str,
        starting: Starting,
        asked: (String, Access, u8),
    ) -> Option<(String, Access, u8)> {
        let hub = starting.hub.clone();
        starting.apply();
        if self.is_open(id) {
            return Some(asked);
        }
        analytics::capture(&hub, Event::BotRequestStoppedStarting, Map::new());
        None
    }

    /// Marks request `id` taken up. It stays among the open requests meanwhile, so a Stop finds and cancels it; what
    /// starting tells the others runs after this lock is let go (`Starting::apply`).
    pub(super) fn mark_started(&self, id: &str) -> Option<(Starting, (String, Access, u8))> {
        let mut state = self.0.locked();
        let (request, started) = state.open.iter_mut().find(|(r, _)| r.lifetime.request_id == id)?;
        *started = true;
        let asked = (request.lead.clone(), request.access, request.lifetime.hops);
        Some((request.lifetime.mark_started(), asked))
    }

    /// Whether request `id` still waits for its answer.
    pub fn is_open(&self, id: &str) -> bool {
        self.0.locked().open.iter().any(|(r, _)| r.lifetime.request_id == id)
    }

    /// Request `id`, taken out: the caller ends it.
    pub fn take(&self, id: &str) -> Option<BotRequest> {
        let mut state = self.0.locked();
        let at = state.open.iter().position(|(r, _)| r.lifetime.request_id == id)?;
        Some(state.open.remove(at).0)
    }

    /// The requests `wanted` picks, taken out: the caller ends them, or drops them to cancel.
    pub(super) fn take_all(&self, wanted: impl Fn(&BotRequest) -> bool) -> Vec<BotRequest> {
        let mut state = self.0.locked();
        let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut state.open).into_iter().partition(|(r, _)| wanted(r));
        state.open = kept;
        taken.into_iter().map(|(r, _)| r).collect()
    }

    /// Whether a request `bot` sent from `conversation` to a bot here is still open.
    pub(super) fn sent_from(&self, bot: &str, conversation: &str) -> bool {
        self.0.locked().open.iter().any(|(r, _)| {
            matches!(&r.lifetime.back, Back::Local { sender, origin } if sender == bot && origin.as_deref() == Some(conversation))
        })
    }

    pub fn start_turn(&self, bot: &str, turn: impl Into<Turn>) {
        self.2.clear_active_turn(bot);
        let mut state = self.0.locked();
        state.active.insert(bot.to_owned(), turn.into());
        state.paused.remove(bot);
        state.replied.remove(bot);
    }

    /// Whether `turn`'s running turn is answering another bot's request.
    pub(super) fn answering(&self, turn: &str) -> bool {
        matches!(self.0.locked().active.get(turn), Some(Turn::Request))
    }

    /// The relay context carried by an open request `id`, if any.
    pub fn relay_for(&self, id: &str) -> Option<super::relay::RelayContext> {
        self.0
            .locked()
            .open
            .iter()
            .find(|(r, _)| r.lifetime.request_id == id)
            .and_then(|(r, _)| r.relay.clone())
    }

    /// The handoffs `turn`'s running turn is into its chain (0: the user's own turn).
    pub(crate) fn chain_hops(&self, turn: &str) -> Option<u8> {
        let active = self.0.locked().active.get(turn).copied();
        match active {
            Some(Turn::Chat(hops)) => Some(hops),
            Some(Turn::Request) => {
                self.2.active_relay_hops(turn, self.max_hops()).map(|(prev_hops, depth)| prev_hops.max(depth))
            }
            None => None,
        }
    }

    /// Whether this is the first time `turn`'s running turn paused its chain: the user gets one notice a turn.
    pub(super) fn first_pause(&self, turn: &str) -> bool {
        self.0.locked().paused.insert(turn.to_owned())
    }

    /// `bot`'s turn ended (or it was deleted): it can't send more until its next turn.
    pub fn end_turn(&self, bot: &str) {
        {
            let mut state = self.0.locked();
            // Ended once more (a thread's turn ends with its turn and again with its task): what it answered stays.
            // ponytail: an ended request thread's id stays until the host restarts; drop it with the thread if that grows.
            match state.active.remove(bot) {
                Some(Turn::Request) => {
                    state.replied.insert(bot.to_owned());
                }
                Some(Turn::Chat(_)) => {
                    state.replied.remove(bot);
                }
                None => {}
            }
            state.paused.remove(bot);
        }
        self.2.clear_active_turn(bot);
    }
}

impl RequestState {
    fn next_hop(&self, from: &str) -> Result<u8> {
        match self.active.get(from) {
            None => bail!("message_bot works only while your turn runs"),
            Some(Turn::Request) => bail!("message_bot isn't available while answering another bot's request"),
            Some(Turn::Chat(hops)) => Ok(hops.saturating_add(1)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_chain_goes_on_counting_its_hops() {
        let requests = Requests::default();
        requests.start_turn("a", 40);
        assert_eq!(requests.chain_hops("a"), Some(40));
        assert_eq!(requests.reserve_message("a", None).unwrap(), 41);
        requests.start_turn("a", u8::MAX);
        assert_eq!(
            requests.reserve_message("a", None).unwrap(),
            u8::MAX,
            "the count stops at its top, the chain doesn't"
        );
        requests.start_turn("a", Turn::Request);
        assert_eq!(requests.chain_hops("a"), None);
    }

    #[test]
    fn a_limit_past_the_range_is_clamped() {
        let requests = Requests::default();
        assert_eq!(requests.max_hops(), DEFAULT_MAX_HOPS);
        requests.set_max_hops(0);
        assert_eq!(requests.max_hops(), MIN_MAX_HOPS);
        requests.set_max_hops(200);
        assert_eq!(requests.max_hops(), MAX_MAX_HOPS);
    }

    #[test]
    fn a_bot_answering_a_request_cannot_send() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Request);
        assert!(
            requests.reserve_message("a", None).unwrap_err().to_string().contains("answering another bot's request")
        );
        assert_eq!(requests.0.locked().messages, 0);
    }

    #[test]
    fn a_bot_outside_a_turn_cannot_send() {
        let requests = Requests::default();
        assert!(
            requests.reserve_message("a", None).unwrap_err().to_string().contains("works only while your turn runs")
        );
        requests.start_turn("a", 0);
        requests.end_turn("a");
        assert!(requests.reserve_message("a", None).is_err());
    }

    const CAP: Option<usize> = Some(16);

    #[test]
    fn sender_quota_leaves_capacity_for_other_bots() {
        let requests = Requests::default();
        for bot in ["a", "b"] {
            requests.start_turn(bot, 0);
        }
        for _ in 0..16 {
            requests.reserve_message("a", CAP).unwrap();
        }
        let result = requests.reserve_message("a", CAP);
        assert!(matches!(result.unwrap_err().downcast_ref(), Some(Full(16))));
        assert_eq!(requests.0.locked().messages, 16);
        requests.reserve_message("a", None).unwrap();
        requests.release_message("a");
        requests.reserve_message("b", CAP).unwrap();
        requests.release_message("a");
        requests.reserve_message("a", CAP).unwrap();
        for _ in 0..16 {
            requests.release_message("a");
        }
        requests.release_message("b");
        let state = requests.0.locked();
        assert_eq!(state.messages, 0);
        assert!(state.messages_by_sender.is_empty());
    }

    #[test]
    fn concurrent_reservations_cannot_exceed_the_sender_quota() {
        let requests = Requests::default();
        requests.start_turn("a", 0);
        let barrier = std::sync::Barrier::new(64);
        let admitted = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..64)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        requests.reserve_message("a", CAP).is_ok()
                    })
                })
                .collect();
            handles.into_iter().map(|handle| handle.join().unwrap()).filter(|admitted| *admitted).count()
        });
        assert_eq!(admitted, 16);
        assert_eq!(requests.0.locked().messages, admitted);
        for _ in 0..admitted {
            requests.release_message("a");
        }
        assert!(requests.0.locked().messages_by_sender.is_empty());
    }

    #[test]
    fn relay_request_reservation_preserves_monotonic_upstream_hops() {
        let requests = Requests::default();
        requests.start_turn("b", Turn::Request);
        let root = super::super::relay::RelayContext::root("req-1", "a", "b", 3, Access::Allow, 50)
            .expect("root relay");
        requests.set_active_relay("b", "req-1", 10, root);
        assert_eq!(requests.chain_hops("b"), Some(10));
        assert_eq!(requests.reserve_message("b", None).unwrap(), 11);

        let deeper = super::super::relay::RelayContext {
            root_request_id: "req-0".into(),
            parent_request_id: "req-1".into(),
            call_chain: vec!["a".into(), "b".into(), "c".into()],
            depth: 2,
            max_depth: 4,
            access: Access::Allow,
        };
        requests.set_active_relay("b", "req-2", 0, deeper);
        assert_eq!(requests.chain_hops("b"), Some(2));
        assert_eq!(requests.reserve_message("b", None).unwrap(), 3);

        requests.release_message("b");
        requests.release_message("b");
        assert_eq!(requests.0.locked().messages, 0);
    }
}
