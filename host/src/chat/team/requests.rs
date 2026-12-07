//! Admission, capacity and the hop limit for bot messages.

use crate::LockExt;
use anyhow::{Result, bail, ensure};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use super::MAX_PENDING_MESSAGES;
use super::hops::{DEFAULT_MAX_HOPS, MAX_MAX_HOPS, MIN_MAX_HOPS};
use super::relay::{RelayBook, RelayContext};

pub(super) const MAX_PENDING_MESSAGES_PER_SENDER: usize = 16;

/// Nothing waits on a message, so there is no wait graph: capacity and the chain's hop count
/// bound what bots can start.
pub struct Requests(pub(super) Mutex<RequestState>, AtomicU8);

impl Default for Requests {
    fn default() -> Self {
        Self(Mutex::default(), AtomicU8::new(DEFAULT_MAX_HOPS))
    }
}

/// A running turn, as bot messages see it.
#[derive(Clone, Copy)]
pub enum Turn {
    /// A turn in the bot's own chat, `hops` handoffs into a chain (0 for the user's own turn).
    Chat(u8),
    /// Answering another bot's request: the answer goes back in its reply, so it messages no one.
    Request,
}

#[derive(Default)]
pub(super) struct RequestState {
    /// Bots in a turn.
    pub(super) active: HashMap<String, Turn>,
    pub(super) messages: usize,
    pub(super) messages_by_sender: HashMap<String, usize>,
    /// Turns whose chain already stopped at the hop limit: the user gets one notice per turn.
    stopped: HashSet<String>,
    relays: RelayBook,
}

impl Requests {
    /// The handoff limit in force.
    pub fn max_hops(&self) -> u8 {
        self.1.load(Ordering::Relaxed)
    }

    /// The user's new limit, clamped to the range it may hold.
    pub fn set_max_hops(&self, limit: u8) {
        self.1.store(limit.clamp(MIN_MAX_HOPS, MAX_MAX_HOPS), Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn reserve_message(&self, from: &str) -> Result<u8> {
        self.reserve_message_in(from, from)
    }

    /// Takes one of `from`'s places for a message it sends from `turn`'s running turn: its own, or that of a thread of
    /// its that acts as it. The chain's hops so far are that turn's.
    pub(super) fn reserve_message_in(&self, from: &str, turn: &str) -> Result<u8> {
        let mut state = self.0.locked();
        let hops = state.next_hop(turn, self.max_hops())?;
        state.reserve_slot(from)?;
        Ok(hops)
    }

    /// A relay handoff uses the chain's budget when one was explicitly supplied; otherwise this is the old reserve.
    pub(super) fn reserve_message_with(
        &self,
        from: &str,
        turn: &str,
        to: &str,
        relay: Option<&RelayContext>,
    ) -> Result<(u8, Option<RelayContext>)> {
        match relay {
            Some(chain) => {
                let (hops, next) = self.reserve_relay_hop(from, turn, to, chain)?;
                Ok((hops, Some(next)))
            }
            None => Ok((self.reserve_message_in(from, turn)?, None)),
        }
    }

    /// Takes a slot for an explicit relay hop under the same `Requests` mutex, so concurrent chains
    /// cannot overspend capacity, bypass hop budgets or revisit a bot on the chain.
    pub(super) fn reserve_relay_hop(
        &self,
        from: &str,
        turn: &str,
        to: &str,
        relay: &RelayContext,
    ) -> Result<(u8, RelayContext)> {
        let mut state = self.0.locked();
        let global_hops = match state.active.get(turn) {
            Some(Turn::Request) => relay.origin_hops.saturating_add(relay.depth),
            Some(&Turn::Chat(hops)) => hops,
            None => bail!("the requesting bot is no longer working"),
        };
        let limit = self.max_hops();
        if state.at_hop_limit(turn, limit) || global_hops >= limit {
            bail!(
                "bot request hop limit ({limit}) reached: the user has a Continue button in the chat to start a new chain; tell them where things stand and end your turn"
            );
        }
        relay.validate(from, to)?;
        ensure!(relay.depth < relay.hops, "relay budget is exhausted");
        state.reserve_slot(from)?;
        let mut next = relay.advance(to);
        if matches!(state.active.get(turn), Some(Turn::Chat(_))) {
            next.origin_hops = global_hops;
        }
        Ok((global_hops.saturating_add(1), next))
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

    pub fn start_turn(&self, bot: &str, turn: Turn) {
        let mut state = self.0.locked();
        state.active.insert(bot.to_owned(), turn);
        state.stopped.remove(bot);
        if matches!(turn, Turn::Chat(_)) {
            state.relays.clear_turn(bot);
        }
    }

    pub(super) fn turn_kind(&self, turn: &str) -> Option<Turn> {
        self.0.locked().active.get(turn).copied()
    }

    pub(super) fn start_relay_turn(&self, turn: &str, request_id: &str, chain: &RelayContext) {
        self.0.locked().relays.set_turn(turn, request_id, chain);
    }

    pub(super) fn clear_relay_turn(&self, turn: &str) {
        self.0.locked().relays.clear_turn(turn);
    }

    pub(super) fn turn_relay(&self, turn: &str) -> Option<(String, RelayContext)> {
        self.0.locked().relays.turn_chain(turn)
    }

    pub(super) fn mark_handed_relay(&self, turn: Option<&str>, request_id: &str) {
        self.0.locked().relays.mark_handed(turn, request_id);
    }

    pub(super) fn unmark_handed_relay(&self, turn: Option<&str>, request_id: &str) {
        self.0.locked().relays.unmark_handed(turn, request_id);
    }

    pub(super) fn take_handed_relay(&self, request_id: &str) -> bool {
        self.0.locked().relays.take_handed(request_id)
    }

    pub(super) fn settle_relay(&self, chain_id: &str) -> bool {
        self.0.locked().relays.settle_once(chain_id)
    }

    /// Whether `turn`'s running turn may make no more handoffs.
    pub(super) fn at_hop_limit(&self, turn: &str) -> bool {
        self.0.locked().at_hop_limit(turn, self.max_hops())
    }

    /// Whether this is the first time `turn`'s running turn was stopped at a limit: the user gets one notice a turn.
    pub(super) fn first_stop(&self, turn: &str) -> bool {
        self.0.locked().stopped.insert(turn.to_owned())
    }

    /// Whether `bot`'s running turn answers another bot's request.
    pub fn answering(&self, bot: &str) -> bool {
        matches!(self.0.locked().active.get(bot), Some(Turn::Request))
    }

    /// `bot`'s turn ended (or it was deleted): it can't send more until its next turn.
    pub fn end_turn(&self, bot: &str) {
        let mut state = self.0.locked();
        state.active.remove(bot);
        state.stopped.remove(bot);
        state.relays.clear_turn(bot);
    }
}

impl RequestState {
    fn reserve_slot(&mut self, from: &str) -> Result<()> {
        if self.messages >= MAX_PENDING_MESSAGES {
            bail!("too many pending bot messages");
        }
        let count = self.messages_by_sender.entry(from.to_owned()).or_default();
        if *count >= MAX_PENDING_MESSAGES_PER_SENDER {
            bail!("too many pending bot messages from this bot (limit {MAX_PENDING_MESSAGES_PER_SENDER})");
        }
        *count += 1;
        self.messages += 1;
        Ok(())
    }

    fn at_hop_limit(&self, turn: &str, limit: u8) -> bool {
        matches!(self.active.get(turn), Some(&Turn::Chat(hops)) if hops >= limit)
    }

    fn next_hop(&self, from: &str, limit: u8) -> Result<u8> {
        if self.at_hop_limit(from, limit) {
            bail!(
                "bot request hop limit ({limit}) reached: the user has a Continue button in the chat to start a new chain; tell them where things stand and end your turn"
            )
        }
        match self.active.get(from) {
            None => bail!("the requesting bot is no longer working"),
            Some(Turn::Request) => {
                bail!(
                    "message_bot isn't available while answering another bot's request: say what you need in your reply"
                )
            }
            Some(&Turn::Chat(hops)) => Ok(hops + 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_limit_is_fifty() {
        let requests = Requests::default();
        assert_eq!(requests.max_hops(), DEFAULT_MAX_HOPS);
        assert_eq!(DEFAULT_MAX_HOPS, 50);
    }

    #[test]
    fn a_limit_past_the_range_is_clamped() {
        let requests = Requests::default();
        requests.set_max_hops(0);
        assert_eq!(requests.max_hops(), MIN_MAX_HOPS);
        requests.set_max_hops(200);
        assert_eq!(requests.max_hops(), MAX_MAX_HOPS);
    }

    #[test]
    fn the_limits_at_each_end_admit_exactly_that_many_handoffs() {
        for limit in [MIN_MAX_HOPS, MAX_MAX_HOPS] {
            let requests = Requests::default();
            requests.set_max_hops(limit);
            requests.start_turn("a", Turn::Chat(limit - 1));
            assert_eq!(requests.reserve_message("a").unwrap(), limit);
            requests.start_turn("a", Turn::Chat(limit));
            assert!(requests.reserve_message("a").unwrap_err().to_string().contains("hop limit"));
        }
    }

    #[test]
    fn the_refusal_names_the_limit_in_force() {
        let requests = Requests::default();
        requests.set_max_hops(7);
        requests.start_turn("a", Turn::Chat(7));
        let error = requests.reserve_message("a").unwrap_err().to_string();
        assert!(error.contains("hop limit (7)"), "{error}");
        assert!(!error.contains('8'), "the old hardcoded limit is gone: {error}");
    }

    #[test]
    fn exhausted_chain_rejects_messages_without_reserving_capacity() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Chat(DEFAULT_MAX_HOPS));
        let message = requests.reserve_message("a");
        assert!(message.unwrap_err().to_string().contains("hop limit"));
        assert_eq!(requests.0.locked().messages, 0);
        requests.start_turn("a", Turn::Chat(0));
        assert_eq!(requests.reserve_message("a").unwrap(), 1);
    }

    #[test]
    fn last_allowed_handoff_is_admitted() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Chat(DEFAULT_MAX_HOPS - 1));
        assert_eq!(requests.reserve_message("a").unwrap(), DEFAULT_MAX_HOPS);
    }

    #[test]
    fn a_bot_answering_a_request_cannot_send() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Request);
        assert!(requests.reserve_message("a").unwrap_err().to_string().contains("answering another bot's request"));
        assert_eq!(requests.0.locked().messages, 0);
    }

    #[test]
    fn a_bot_outside_a_turn_cannot_send() {
        let requests = Requests::default();
        assert!(requests.reserve_message("a").unwrap_err().to_string().contains("no longer working"));
        requests.start_turn("a", Turn::Chat(0));
        requests.end_turn("a");
        assert!(requests.reserve_message("a").is_err());
    }

    #[test]
    fn sender_quota_leaves_capacity_for_other_bots() {
        let requests = Requests::default();
        for bot in ["a", "b"] {
            requests.start_turn(bot, Turn::Chat(0));
        }
        for _ in 0..MAX_PENDING_MESSAGES_PER_SENDER {
            requests.reserve_message("a").unwrap();
        }
        let result = requests.reserve_message("a");
        assert!(result.unwrap_err().to_string().contains("from this bot (limit 16)"));
        assert_eq!(requests.0.locked().messages, MAX_PENDING_MESSAGES_PER_SENDER);
        requests.reserve_message("b").unwrap();
        requests.release_message("a");
        requests.reserve_message("a").unwrap();
        for _ in 0..MAX_PENDING_MESSAGES_PER_SENDER {
            requests.release_message("a");
        }
        requests.release_message("b");
        let state = requests.0.locked();
        assert_eq!(state.messages, 0);
        assert!(state.messages_by_sender.is_empty());
    }

    #[test]
    fn global_capacity_still_bounds_messages_from_multiple_senders() {
        let requests = Requests::default();
        for bot in ["a", "b", "c", "d"] {
            requests.start_turn(bot, Turn::Chat(0));
            for _ in 0..MAX_PENDING_MESSAGES_PER_SENDER {
                requests.reserve_message(bot).unwrap();
            }
        }
        assert_eq!(requests.0.locked().messages, MAX_PENDING_MESSAGES);
        requests.start_turn("e", Turn::Chat(0));
        let result = requests.reserve_message("e");
        assert_eq!(result.unwrap_err().to_string(), "too many pending bot messages");
        assert!(!requests.0.locked().messages_by_sender.contains_key("e"));
        requests.release_message("a");
        requests.reserve_message("e").unwrap();
        assert_eq!(requests.0.locked().messages, MAX_PENDING_MESSAGES);
    }

    #[test]
    fn relay_hop_is_refused_without_an_explicit_context() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Request);
        let chain = RelayContext { visited: vec!["a".into()], ..RelayContext::start("a", 1, "c").unwrap() };
        let error = requests.reserve_message_with("a", "a", "b", None).unwrap_err().to_string();
        assert_eq!(
            error,
            "message_bot isn't available while answering another bot's request: say what you need in your reply"
        );
        assert!(requests.reserve_message_with("a", "a", "b", Some(&chain)).is_ok());
        assert_eq!(requests.0.locked().messages, 1);
    }

    #[test]
    fn relay_loop_is_rejected_without_consuming_capacity() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Request);
        requests.start_turn("a_origin", Turn::Chat(0));
        let chain = RelayContext::start("a", 1, "b").unwrap();
        let looped = chain.advance("b");
        let error = requests.reserve_message_with("a", "a", "a", Some(&looped)).unwrap_err().to_string();
        assert!(error.contains("relay loop: a already visited"), "{error}");
        assert_eq!(requests.0.locked().messages, 0);
    }

    #[test]
    fn relay_budget_exhaustion_is_reported_and_does_not_recurse() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Request);
        let chain = RelayContext { depth: 1, ..RelayContext::start("a", 1, "b").unwrap() };
        let error = requests.reserve_message_with("a", "a", "c", Some(&chain)).unwrap_err().to_string();
        assert!(error.contains("relay budget is exhausted"), "{error}");
        assert_eq!(requests.0.locked().messages, 0);
    }

    #[test]
    fn concurrent_relay_reservations_cannot_exceed_global_capacity() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Request);
        let chain = RelayContext::start("a", 5, "b").unwrap();
        for target in ["c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q"] {
            requests.reserve_message_with("a", "a", target, Some(&chain)).unwrap();
        }
        let barrier = std::sync::Barrier::new(4);
        let admitted = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        requests.reserve_message_with("a", "a", "z", Some(&chain)).is_ok()
                    })
                })
                .collect();
            handles.into_iter().map(|handle| handle.join().unwrap()).filter(|ok| *ok).count()
        });
        assert_eq!(admitted, 1);
        assert_eq!(requests.0.locked().messages, MAX_PENDING_MESSAGES_PER_SENDER);
    }

    #[test]
    fn concurrent_reservations_cannot_exceed_the_sender_quota() {
        let requests = Requests::default();
        requests.start_turn("a", Turn::Chat(0));
        let barrier = std::sync::Barrier::new(MAX_PENDING_MESSAGES);
        let admitted = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..MAX_PENDING_MESSAGES)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        requests.reserve_message("a").is_ok()
                    })
                })
                .collect();
            handles.into_iter().map(|handle| handle.join().unwrap()).filter(|admitted| *admitted).count()
        });
        assert_eq!(admitted, MAX_PENDING_MESSAGES_PER_SENDER);
        assert_eq!(requests.0.locked().messages, admitted);
        for _ in 0..admitted {
            requests.release_message("a");
        }
        assert!(requests.0.locked().messages_by_sender.is_empty());
    }
}
