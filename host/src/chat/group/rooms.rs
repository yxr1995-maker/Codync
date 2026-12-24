//! Room turns per group: which one is current, which one runs, and the late answers and members' own words waiting
//! for one.
//!
//! A member's answer can land after the room turn that asked it stopped waiting (it ran past [`MEMBER_TIMEOUT`]).
//! Who it @-mentions gets a *late* room turn: right away when no room turn runs, or once the running one ends. A
//! message of the user's allows [`MAX_LATE_TURNS`] of them; Stop allows none until the user writes again.
//!
//! A member speaks up by itself when a report of its task or a follow-up it set comes back to the group
//! ([`super::speak`]): its turn starts the same way, right away or after the running one. The user's next message or
//! Stop drops one that hasn't started, handed back for its caller to place elsewhere. In two bots' conversation the
//! user's message drops nothing: a member speaking up finishes, the user's room turn goes next, then what waited.

use super::MEMBER_TIMEOUT;
use super::speak::Speak;
use crate::LockExt;
use crate::store::{Lane, now_ms};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, watch};

/// Late room turns per message of the user's, so members handing work back and forth late can't go on forever.
pub(super) const MAX_LATE_TURNS: u32 = 3;
/// A room turn to run (retained for internal unit tests calling `run`).
#[cfg(test)]
pub(super) struct Turn {
    pub epoch: u64,
    /// A late turn: the `seq` of the oldest late answer it follows up (`None`: started directly).
    pub late: Option<i64>,
    /// A bot-initiated turn (`message_group`): the `seq` of the entry that triggered it (`None`: user's last message).
    pub since: Option<i64>,
    /// A queued or steered user entry starting this turn (`None`: initial `start`, `start_from`, or `late`).
    pub entry_id: Option<String>,
    /// Sequence floor for agent replies belonging to a dequeued or steered turn.
    pub after_seq: Option<i64>,
}

/// One member dispatch unit queued in the room's slot pool.
#[derive(Clone, Debug)]
pub(super) struct PendingAsk {
    pub member_id: String,
    pub member_gen: u64,
    pub round: usize,
    pub budget_id: u64,
    pub entry_id: Option<String>,
    pub after_seq: Option<i64>,
    pub since: Option<i64>,
    pub late: Option<i64>,
    pub cited_seq: Option<i64>,
    pub forced_steer: bool,
    pub trigger_seq: i64,
}

#[derive(Clone)]
struct RemoteActive {
    id: uuid::Uuid,
    epoch: u64,
    member: String,
    activity: String,
    started_at: i64,
}

#[derive(Clone)]
struct QueuedEntry {
    entry_id: String,
    lane: Lane,
}

struct Room {
    /// Room-wide epoch bumped on Stop, watchdog trip, or `pause_chatter` (never by Rule d concurrent messages or Rule b steers).
    epoch: u64,
    /// The epoch of the room coordinator running now.
    running: Option<u64>,
    /// Per-member generation bumped when `steer()` targets that specific member so stale replies drop without affecting peers.
    member_gen: HashMap<String, u64>,
    /// User messages queued while concurrency slots are full or their target member is busy, oldest first.
    queued: VecDeque<QueuedEntry>,
    /// Member dispatches waiting for an open concurrency slot or their own single-flight turn to free up.
    pending_asks: VecDeque<PendingAsk>,
    /// Member IDs whose active coordinator task must be aborted by a targeted `steer()`.
    steered_cancels: Vec<String>,
    /// The oldest late answer (its `seq`) no room turn has followed up yet.
    pending: Option<i64>,
    /// Late room turns since the user's last message.
    late_turns: u32,
    /// L2 watchdog (`on_group_turn` Fuse) paused automatic replies until the user writes or Stop.
    tripped: bool,
    /// Remote member currently being awaited in the foreground.
    remote: Vec<RemoteActive>,
    /// Members whose room turn is currently in flight (`member_id -> member_gen`); one reply thread at a time.
    inflight: HashMap<String, u64>,
    epoch_tx: watch::Sender<u64>,
    user_epoch_tx: watch::Sender<u64>,
    stop_tx: watch::Sender<u64>,
    /// Members waiting to speak up by themselves, first come first.
    speaking: VecDeque<Speak>,
    /// Wakes the running room coordinator when new asks, queued entries, steers, or stop/trip occur.
    wake: Arc<Notify>,
    next_budget_id: u64,
}

impl Default for Room {
    fn default() -> Self {
        let (epoch_tx, _) = watch::channel(0);
        let (user_epoch_tx, _) = watch::channel(0);
        let (stop_tx, _) = watch::channel(0);
        Self {
            epoch: 0,
            running: None,
            member_gen: HashMap::new(),
            queued: VecDeque::new(),
            pending_asks: VecDeque::new(),
            steered_cancels: Vec::new(),
            pending: None,
            late_turns: 0,
            tripped: false,
            remote: Vec::new(),
            inflight: HashMap::new(),
            epoch_tx,
            user_epoch_tx,
            stop_tx,
            speaking: VecDeque::new(),
            wake: Arc::new(Notify::new()),
            next_budget_id: 0,
        }
    }
}

impl Room {
    fn gen_of(&self, member: &str) -> u64 {
        self.member_gen.get(member).copied().unwrap_or(0)
    }

    fn alloc_budget(&mut self) -> u64 {
        self.next_budget_id += 1;
        self.next_budget_id
    }

    fn effective_active_slots(&self, effective_limit: usize) -> usize {
        let pending_idle = self
            .pending_asks
            .iter()
            .filter(|a| !self.inflight.contains_key(&a.member_id))
            .map(|a| a.member_id.as_str())
            .collect::<HashSet<_>>()
            .len();
        let inflight = self.inflight.len();
        inflight.max((inflight + pending_idle).min(effective_limit))
    }

    fn member_is_busy(&self, member: &str) -> bool {
        self.inflight.contains_key(member) || self.pending_asks.iter().any(|a| a.member_id == member)
    }

    #[cfg(test)]
    fn begin(&mut self, late: Option<i64>, since: Option<i64>) -> Turn {
        self.epoch += 1;
        self.running = Some(self.epoch);
        self.remote.clear();
        self.inflight.clear();
        self.steered_cancels.clear();
        let _ = self.epoch_tx.send(self.epoch);
        Turn { epoch: self.epoch, late, since, entry_id: None, after_seq: None }
    }

    fn begin_coordinator(&mut self) -> u64 {
        self.epoch += 1;
        self.running = Some(self.epoch);
        self.remote.clear();
        self.inflight.clear();
        self.steered_cancels.clear();
        let _ = self.epoch_tx.send(self.epoch);
        self.epoch
    }

    fn push_ask(&mut self, mut ask: PendingAsk) {
        ask.member_gen = self.gen_of(&ask.member_id);
        self.pending_asks.retain(|existing| existing.member_id != ask.member_id || existing.forced_steer);
        self.pending_asks.push_back(ask);
    }

    fn reset_active_state(&mut self) {
        self.epoch += 1;
        self.running = None;
        self.remote.clear();
        self.inflight.clear();
        self.pending_asks.clear();
        self.steered_cancels.clear();
        self.member_gen.clear();
        self.pending = None;
        self.late_turns = MAX_LATE_TURNS;
        let _ = self.epoch_tx.send(self.epoch);
        let next_user = *self.user_epoch_tx.borrow() + 1;
        let _ = self.user_epoch_tx.send(next_user);
        let next_stop = *self.stop_tx.borrow() + 1;
        let _ = self.stop_tx.send(next_stop);
        self.wake.notify_one();
    }
}

/// Room turns per group (keyed by its lane's chat).
pub struct Rooms {
    room_states: Mutex<HashMap<String, Room>>,
    /// Serializes persisted route claims through synchronous room admission.
    pub(super) dispatch: Mutex<HashSet<String>>,
    /// How long the room waits on a member: [`MEMBER_TIMEOUT`], overridable via
    /// `CODYNC_GROUP_MEMBER_TIMEOUT_MS` for end-to-end tests.
    member_timeout: Mutex<Duration>,
}

impl Default for Rooms {
    fn default() -> Self {
        let timeout = std::env::var("CODYNC_GROUP_MEMBER_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .map_or(MEMBER_TIMEOUT, Duration::from_millis);
        Self { room_states: Mutex::default(), dispatch: Mutex::default(), member_timeout: Mutex::new(timeout) }
    }
}

impl Rooms {
    /// Starts a direct turn handle (used by internal tests calling `run` / `begin_member`).
    #[cfg(test)]
    pub(super) fn start(&self, lane: &Lane) -> (Turn, Vec<Speak>) {
        let mut rooms = self.room_states.locked();
        let room = rooms.entry(lane.chat.clone()).or_default();
        room.pending = None;
        room.late_turns = 0;
        room.tripped = false;
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        let dropped = room.speaking.drain(..).collect();
        (room.begin(None, None), dropped)
    }

    #[cfg(test)]
    pub(crate) fn queued_members_for_test(&self, group_id: &str) -> Vec<String> {
        self.room_states
            .locked()
            .get(group_id)
            .map_or_else(Vec::new, |room| room.speaking.iter().map(|s| s.member.clone()).collect())
    }

    /// Holds a test-driven conversation without starting its real coordinator.
    #[cfg(test)]
    pub(crate) fn hold_for_test(&self, lane: &Lane) {
        let (_, dropped) = self.start(lane);
        assert!(dropped.is_empty(), "a new test conversation has no waiting speakers");
    }

    /// Whether reports of `member`'s tasks wait for their turn in `group`.
    pub fn reports_waiting(&self, group: &str, member: &str) -> bool {
        self.room_states.locked().get(group).is_some_and(|room| {
            room.speaking.iter().any(|s| s.member == member && matches!(s.why, super::speak::Why::Reports(_)))
        })
    }

    pub(super) fn room_wake(&self, group_id: &str) -> Arc<Notify> {
        let mut rooms = self.room_states.locked();
        Arc::clone(&rooms.entry(group_id.to_owned()).or_default().wake)
    }

    pub(super) fn subscribe_epoch(&self, group_id: &str) -> watch::Receiver<u64> {
        let mut rooms = self.room_states.locked();
        rooms.entry(group_id.to_owned()).or_default().epoch_tx.subscribe()
    }

    /// Rule d: returns `true` when an incoming group message must enter `queued` (no free concurrency slot or all
    /// resolved target members are currently busy).
    pub(super) fn should_queue(&self, group_id: &str, targets: &[String], effective_limit: usize) -> bool {
        let rooms = self.room_states.locked();
        let Some(room) = rooms.get(group_id) else {
            return false;
        };
        if room.running.is_none() || targets.is_empty() {
            return false;
        }
        let active = room.effective_active_slots(effective_limit);
        if active >= effective_limit {
            return true;
        }
        !targets.iter().any(|target| !room.member_is_busy(target))
    }

    /// Dispatches a `sent` user message into the room's slot pool without cancelling currently running peers.
    /// Returns `(Some(epoch_to_spawn), dropped_speaks, budget_id)`.
    #[expect(clippy::too_many_arguments, reason = "keep_speaks controls conversation room visibility")]
    pub(super) fn dispatch_asks(
        &self,
        lane: &Lane,
        targets: &[String],
        entry_id: Option<&str>,
        since: Option<i64>,
        trigger_seq: i64,
        is_user_trigger: bool,
        keep_speaks: bool,
    ) -> (Option<u64>, Vec<Speak>, u64) {
        let mut rooms = self.room_states.locked();
        let room = rooms.entry(lane.chat.clone()).or_default();
        if is_user_trigger {
            room.pending = None;
            room.late_turns = 0;
            room.tripped = false;
            let next_user = *room.user_epoch_tx.borrow() + 1;
            let _ = room.user_epoch_tx.send(next_user);
        }
        let dropped = if is_user_trigger && !keep_speaks { room.speaking.drain(..).collect() } else { Vec::new() };
        let budget_id = room.alloc_budget();
        for target in targets {
            room.push_ask(PendingAsk {
                member_id: target.clone(),
                member_gen: 0,
                round: 0,
                budget_id,
                entry_id: entry_id.map(str::to_owned),
                after_seq: None,
                since,
                late: None,
                cited_seq: None,
                forced_steer: false,
                trigger_seq,
            });
        }
        if room.running.is_some() {
            room.wake.notify_one();
            (None, dropped, budget_id)
        } else if targets.is_empty() {
            (None, dropped, budget_id)
        } else {
            (Some(room.begin_coordinator()), dropped, budget_id)
        }
    }

    /// A member speaks up in `lane` by itself: starts the coordinator when idle, else queues in `room.speaking`.
    pub(super) fn speak(&self, lane: &Lane, speak: Speak) -> Option<u64> {
        let mut rooms = self.room_states.locked();
        let room = rooms.entry(lane.chat.clone()).or_default();
        if room.running.is_none() {
            room.speaking.push_back(speak);
            return Some(room.begin_coordinator());
        }
        let mut speak = speak;
        for waiting in &mut room.speaking {
            speak = waiting.join(speak)?;
        }
        room.speaking.push_back(speak);
        room.wake.notify_one();
        None
    }

    /// A member's answer that @-mentions someone landed at `seq` after its room turn stopped waiting: starts the
    /// coordinator if idle and allowance remains, else records `pending` for the running coordinator.
    pub(super) fn late(&self, lane: &Lane, seq: i64) -> Option<u64> {
        let mut rooms = self.room_states.locked();
        let room = rooms.entry(lane.chat.clone()).or_default();
        if room.tripped {
            return None;
        }
        room.pending = Some(room.pending.map_or(seq, |p| p.min(seq)));
        if room.running.is_some() {
            room.wake.notify_one();
            return None;
        }
        if room.late_turns >= MAX_LATE_TURNS {
            room.pending = None;
            return None;
        }
        Some(room.begin_coordinator())
    }

    pub(crate) fn is_running(&self, group_id: &str) -> bool {
        self.room_states.locked().get(group_id).is_some_and(|room| room.running.is_some())
    }

    /// Queues `entry_id` on `lane` if a room coordinator is currently running, dropping any unstarted member
    /// speaks/follow-ups unless `keep_speaks` (two-bot conversation); returns `None` if the room is idle.
    pub(super) fn enqueue_if_running(&self, lane: &Lane, entry_id: &str, keep_speaks: bool) -> Option<Vec<Speak>> {
        let mut rooms = self.room_states.locked();
        let room = rooms.get_mut(&lane.chat)?;
        room.running?;
        if !room.queued.iter().any(|q| q.entry_id == entry_id) {
            room.queued.push_back(QueuedEntry { entry_id: entry_id.to_owned(), lane: lane.clone() });
        }
        let dropped = if keep_speaks { Vec::new() } else { room.speaking.drain(..).collect() };
        room.wake.notify_one();
        Some(dropped)
    }

    /// Rule b: promotes a queued entry to run immediately on ONLY `targets` (admin or fallback), without bumping
    /// `room.epoch` or cancelling non-target members in flight.
    pub(super) fn steer_entry_targeted(
        &self,
        lane: &Lane,
        entry_id: &str,
        targets: &[String],
        after_seq: Option<i64>,
        trigger_seq: i64,
        keep_speaks: bool,
    ) -> Option<(Option<u64>, Vec<Speak>, u64)> {
        let mut rooms = self.room_states.locked();
        let room = rooms.get_mut(&lane.chat)?;
        let pos = room.queued.iter().position(|q| q.entry_id == entry_id && &q.lane == lane)?;
        room.queued.remove(pos);
        room.pending = None;
        room.late_turns = 0;
        room.tripped = false;
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        let dropped = if keep_speaks { Vec::new() } else { room.speaking.drain(..).collect() };
        let budget_id = room.alloc_budget();
        for target in targets.iter().rev() {
            let generation = room.member_gen.entry(target.clone()).or_insert(0);
            *generation += 1;
            let new_gen = *generation;
            room.inflight.remove(target);
            room.remote.retain(|r| r.member != *target);
            if !room.steered_cancels.contains(target) {
                room.steered_cancels.push(target.clone());
            }
            room.pending_asks.retain(|ask| ask.member_id != *target);
            room.pending_asks.push_front(PendingAsk {
                member_id: target.clone(),
                member_gen: new_gen,
                round: 0,
                budget_id,
                entry_id: Some(entry_id.to_owned()),
                after_seq,
                since: None,
                late: None,
                cited_seq: None,
                forced_steer: true,
                trigger_seq,
            });
        }
        let spawn_epoch = if room.running.is_some() {
            room.wake.notify_one();
            None
        } else {
            Some(room.begin_coordinator())
        };
        Some((spawn_epoch, dropped, budget_id))
    }

    /// Removes a queued entry before it runs.
    pub(super) fn unqueue_entry(&self, group_id: &str, entry_id: &str) -> bool {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group_id) else {
            return false;
        };
        let Some(pos) = room.queued.iter().position(|q| q.entry_id == entry_id) else {
            return false;
        };
        room.queued.remove(pos);
        true
    }

    pub(super) fn take_steered_cancels(&self, group_id: &str, epoch: u64) -> Vec<String> {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group_id).filter(|r| r.epoch == epoch) else {
            return Vec::new();
        };
        std::mem::take(&mut room.steered_cancels)
    }

    pub(super) fn pop_forced_steers(&self, group_id: &str, epoch: u64, active: &HashSet<String>) -> Vec<PendingAsk> {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group_id).filter(|r| r.epoch == epoch && !r.tripped) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut picked = HashSet::new();
        let mut rest = VecDeque::with_capacity(room.pending_asks.len());
        while let Some(ask) = room.pending_asks.pop_front() {
            if ask.forced_steer && !active.contains(&ask.member_id) && picked.insert(ask.member_id.clone()) {
                out.push(ask);
            } else {
                rest.push_back(ask);
            }
        }
        room.pending_asks = rest;
        out
    }

    pub(super) fn pop_ready_ask(
        &self,
        group_id: &str,
        epoch: u64,
        active: &HashSet<String>,
        round_zero_only: bool,
    ) -> Option<PendingAsk> {
        let mut rooms = self.room_states.locked();
        let room = rooms.get_mut(group_id).filter(|r| r.epoch == epoch && !r.tripped)?;
        let pos = room
            .pending_asks
            .iter()
            .position(|a| !active.contains(&a.member_id) && if round_zero_only { a.round == 0 } else { a.round > 0 })?;
        room.pending_asks.remove(pos)
    }

    pub(super) fn queued_candidates(&self, group_id: &str, lane: &Lane, epoch: u64) -> Vec<String> {
        let rooms = self.room_states.locked();
        let Some(room) = rooms.get(group_id).filter(|r| r.epoch == epoch && !r.tripped) else {
            return Vec::new();
        };
        room.queued.iter().filter(|q| &q.lane == lane).map(|q| q.entry_id.clone()).collect()
    }

    pub(super) fn pending_members(&self, group_id: &str, epoch: u64) -> HashSet<String> {
        let rooms = self.room_states.locked();
        let Some(room) = rooms.get(group_id).filter(|r| r.epoch == epoch) else {
            return HashSet::new();
        };
        room.pending_asks.iter().map(|a| a.member_id.clone()).collect()
    }

    pub(super) fn claim_queued_entry(&self, group_id: &str, epoch: u64, entry_id: &str) -> Option<u64> {
        let mut rooms = self.room_states.locked();
        let room = rooms.get_mut(group_id).filter(|r| r.epoch == epoch && !r.tripped)?;
        let pos = room.queued.iter().position(|q| q.entry_id == entry_id)?;
        room.queued.remove(pos);
        room.pending = None;
        room.late_turns = 0;
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        Some(room.alloc_budget())
    }

    pub(super) fn push_asks(&self, group_id: &str, epoch: u64, asks: Vec<PendingAsk>) {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group_id).filter(|r| r.epoch == epoch && !r.tripped) else {
            return;
        };
        for ask in asks {
            room.push_ask(ask);
        }
    }

    pub(super) fn push_cited_asks(&self, group_id: &str, epoch: u64, asks: Vec<PendingAsk>) {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group_id).filter(|r| r.epoch == epoch && !r.tripped) else {
            return;
        };
        for mut ask in asks {
            if room.pending_asks.iter().any(|existing| existing.member_id == ask.member_id) {
                continue;
            }
            ask.member_gen = room.gen_of(&ask.member_id);
            room.pending_asks.push_back(ask);
        }
    }

    pub(super) fn drop_budget_asks(&self, group_id: &str, epoch: u64, budget_id: u64) -> Vec<String> {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group_id).filter(|r| r.epoch == epoch) else {
            return Vec::new();
        };
        let later: HashSet<String> = room
            .pending_asks
            .iter()
            .filter(|a| a.budget_id == budget_id && a.round > 0)
            .map(|a| a.member_id.clone())
            .collect();
        room.pending_asks.retain(|a| a.budget_id != budget_id);
        later.into_iter().collect()
    }

    pub(super) fn drop_later_round_asks(&self, group_id: &str, epoch: u64) -> Vec<String> {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group_id).filter(|r| r.epoch == epoch) else {
            return Vec::new();
        };
        let later: Vec<String> =
            room.pending_asks.iter().filter(|a| a.round > 0).map(|a| a.member_id.clone()).collect();
        room.pending_asks.retain(|a| a.round == 0);
        later
    }

    pub(super) fn take_late_if_allowed(
        &self,
        group_id: &str,
        epoch: u64,
        allow_late_followup: bool,
    ) -> Option<(i64, u64)> {
        let mut rooms = self.room_states.locked();
        let room = rooms.get_mut(group_id).filter(|r| r.epoch == epoch)?;
        if room.tripped || !allow_late_followup {
            room.pending = None;
            return None;
        }
        if room.late_turns >= MAX_LATE_TURNS {
            room.pending = None;
            return None;
        }
        let late = room.pending.take()?;
        room.late_turns += 1;
        Some((late, room.alloc_budget()))
    }

    pub(crate) fn take_speak_for_coordinator(&self, group_id: &str, epoch: u64) -> Option<Speak> {
        let mut rooms = self.room_states.locked();
        let room = rooms.get_mut(group_id).filter(|r| r.epoch == epoch && !r.tripped)?;
        room.speaking.pop_front()
    }

    pub(super) fn finish_if_idle(&self, group_id: &str, epoch: u64, allow_late_followup: bool) -> bool {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group_id) else {
            return true;
        };
        if room.epoch != epoch {
            return true;
        }
        if !allow_late_followup || room.tripped || room.late_turns >= MAX_LATE_TURNS {
            room.pending = None;
        }
        let has_work = !room.pending_asks.is_empty()
            || !room.steered_cancels.is_empty()
            || !room.queued.is_empty()
            || room.pending.is_some()
            || (!room.tripped && !room.speaking.is_empty());
        if has_work {
            return false;
        }
        room.running = None;
        room.remote.clear();
        room.inflight.clear();
        true
    }

    #[cfg(test)]
    pub(crate) fn start_test_epoch(&self, lane: &Lane) -> u64 {
        self.start(lane).0.epoch
    }

    pub fn current(&self, lane: &Lane, epoch: u64) -> bool {
        self.room_states.locked().get(&lane.chat).is_some_and(|room| room.epoch == epoch)
    }

    pub fn member_gen(&self, lane: &Lane, epoch: u64, member: &str) -> Option<u64> {
        self.room_states
            .locked()
            .get(&lane.chat)
            .filter(|room| room.epoch == epoch && !room.tripped)
            .map(|room| room.gen_of(member))
    }

    pub fn is_member_current(&self, lane: &Lane, epoch: u64, member: &str, member_gen: u64) -> bool {
        self.member_gen(lane, epoch, member).is_some_and(|generation| generation == member_gen)
    }

    /// Reserves one member's slot in the current epoch. A stale epoch or a duplicate is rejected.
    #[cfg(test)]
    pub(super) fn begin_member(&self, group: &str, epoch: u64, member: &str) -> bool {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group).filter(|r| r.epoch == epoch && !r.inflight.contains_key(member)) else {
            return false;
        };
        let generation = room.gen_of(member);
        room.inflight.insert(member.to_owned(), generation);
        true
    }

    /// Reserves one member's slot in `(epoch, member_gen)`. Stale epoch/gen or duplicate is rejected.
    pub(super) fn begin_member_gen(&self, group: &str, epoch: u64, member: &str, member_gen: u64) -> bool {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group) else {
            return false;
        };
        if room.epoch != epoch || room.gen_of(member) != member_gen || room.inflight.contains_key(member) {
            return false;
        }
        room.inflight.insert(member.to_owned(), member_gen);
        true
    }

    /// Releases a member's slot for `epoch`, even after its turn was cancelled or timed out.
    #[cfg(test)]
    pub(super) fn end_member(&self, group: &str, epoch: u64, member: &str) {
        if let Some(room) = self.room_states.locked().get_mut(group)
            && room.epoch == epoch
        {
            room.inflight.remove(member);
        }
    }

    /// Releases a member's slot only if the flight still matches `(epoch, member_gen)` so an aborted steer's
    /// late `Drop` never clears the newer steered flight.
    pub(super) fn end_member_gen(&self, group: &str, epoch: u64, member: &str, member_gen: u64) {
        if let Some(room) = self.room_states.locked().get_mut(group)
            && room.epoch == epoch
            && room.inflight.get(member) == Some(&member_gen)
        {
            room.inflight.remove(member);
        }
    }

    pub(super) fn clear_inflight_for_epoch(&self, group: &str, epoch: u64) {
        if let Some(room) = self.room_states.locked().get_mut(group)
            && room.epoch == epoch
        {
            room.inflight.clear();
        }
    }

    #[cfg(test)]
    pub(super) fn inflight_len(&self, group: &str) -> usize {
        self.room_states.locked().get(group).map_or(0, |room| room.inflight.len())
    }

    /// Stop in `group`: ends its room turn, clears a watchdog trip, and late answers start none until the user
    /// writes again; the queued user entries and members' words that hadn't started are dropped and handed back.
    #[cfg_attr(not(test), expect(dead_code, reason = "test-only convenience wrapper"))]
    pub(super) fn stop(&self, group: &str) -> Option<Vec<Speak>> {
        self.stop_and_drain(group).map(|(_, dropped)| dropped)
    }

    pub(super) fn stop_and_drain(&self, group: &str) -> Option<(Vec<String>, Vec<Speak>)> {
        let mut rooms = self.room_states.locked();
        let room = rooms.get_mut(group)?;
        let drained = room.queued.drain(..).map(|q| q.entry_id).collect();
        room.tripped = false;
        room.reset_active_state();
        let dropped = room.speaking.drain(..).collect();
        Some((drained, dropped))
    }

    /// L2 `on_group_turn` Fuse: pause further automatic replies until the user writes or Stop.
    /// Returns the cancelled epoch and any waiting speaks, or `None` when already superseded / tripped.
    pub(super) fn trip(&self, group: &str, expected_epoch: Option<u64>) -> Option<(u64, Vec<Speak>)> {
        let mut rooms = self.room_states.locked();
        let room = rooms.get_mut(group)?;
        if room.tripped || expected_epoch.is_some_and(|epoch| room.epoch != epoch) {
            return None;
        }
        let cancelled_epoch = room.epoch;
        room.tripped = true;
        room.reset_active_state();
        let dropped = room.speaking.drain(..).collect();
        Some((cancelled_epoch, dropped))
    }

    pub fn is_tripped(&self, group: &str) -> bool {
        self.room_states.locked().get(group).is_some_and(|room| room.tripped)
    }

    /// Pauses ongoing automatic group chatter (`chatPaused: true`) without tripping the watchdog
    /// or cancelling queued user messages: bumps epoch, clears active room state, and suppresses late turns.
    pub(super) fn pause_chatter(&self, group: &str) -> bool {
        let mut rooms = self.room_states.locked();
        let Some(room) = rooms.get_mut(group) else { return false };
        room.reset_active_state();
        true
    }

    pub(super) fn clear_trip(&self, group: &str) {
        if let Some(room) = self.room_states.locked().get_mut(group) {
            room.tripped = false;
        }
    }

    pub(super) fn set_remote(&self, group: &str, epoch: u64, member: &str, activity: &str) {
        let mut rooms = self.room_states.locked();
        let room = rooms.entry(group.to_owned()).or_default();
        if room.epoch != epoch {
            return;
        }
        if let Some(active) = room.remote.iter_mut().find(|r| r.epoch == epoch && r.member == member) {
            activity.clone_into(&mut active.activity);
            return;
        }
        room.remote.push(RemoteActive {
            id: uuid::Uuid::new_v4(),
            epoch,
            member: member.to_owned(),
            activity: activity.to_owned(),
            started_at: now_ms(),
        });
    }

    pub(super) fn clear_remote(&self, group: &str, epoch: u64, member: &str) {
        let mut rooms = self.room_states.locked();
        if let Some(room) = rooms.get_mut(group)
            && let Some(pos) = room.remote.iter().position(|r| r.epoch == epoch && r.member == member)
        {
            room.remote.remove(pos);
        }
    }

    /// Every remote activity in this room; callers publish a full scoped snapshot, never a delta.
    pub(crate) fn remote_activities(&self, group: &str) -> Vec<(String, String, i64, uuid::Uuid)> {
        let rooms = self.room_states.locked();
        rooms
            .get(group)
            .into_iter()
            .flat_map(|room| &room.remote)
            .map(|active| (active.member.clone(), active.activity.clone(), active.started_at, active.id))
            .collect()
    }

    pub(super) fn member_timeout(&self) -> Duration {
        *self.member_timeout.locked()
    }

    #[cfg(test)]
    pub(in crate::chat) fn set_member_timeout(&self, timeout: Duration) {
        *self.member_timeout.locked() = timeout;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_activity_snapshot_keeps_each_admission_independent_and_group_scoped() {
        let rooms = Rooms::default();
        let (turn, _) = rooms.start(&Lane::main("g"));
        rooms.set_remote("g", turn.epoch, "a", "Reading");
        rooms.set_remote("g", turn.epoch, "b", "Building");
        let first = rooms.remote_activities("g");
        assert_eq!(first.len(), 2);
        assert!(rooms.remote_activities("other").is_empty());
        rooms.set_remote("g", turn.epoch, "a", "Writing");
        let update = rooms.remote_activities("g");
        assert_eq!(update[0].3, first[0].3, "activity updates keep the same row");
        assert_eq!(update[0].2, first[0].2, "elapsed time starts at admission");
        rooms.clear_remote("g", turn.epoch, "a");
        assert_eq!(rooms.remote_activities("g"), first[1..]);
        rooms.set_remote("g", turn.epoch, "a", "New turn");
        let next = rooms.remote_activities("g");
        assert_ne!(next[1].3, first[0].3, "a new turn in the same room epoch has a new identity");
        rooms.stop("g");
        assert!(rooms.remote_activities("g").is_empty());
    }

    /// Late answers wait for the room turn that runs, start a few late turns per message of the user's at most,
    /// and none after Stop.
    #[test]
    fn late_room_turns_wait_their_turn_and_are_bounded() {
        let rooms = Rooms::default();
        let main = Lane::main("g");
        let (first, _) = rooms.start(&main);
        assert!(rooms.late(&main, 7).is_none(), "the user's turn runs from the start: a late answer waits for it");
        assert!(rooms.late(&main, 5).is_none());
        assert!(rooms.current(&main, first.epoch), "and doesn't end it");
        let follow_up =
            rooms.take_late_if_allowed("g", first.epoch, true).expect("its end follows the late answers up");
        assert_eq!(follow_up.0, 5, "from the oldest one");
        assert!(rooms.finish_if_idle("g", first.epoch, true), "nothing landed meanwhile");

        for _ in 1..MAX_LATE_TURNS {
            let epoch = rooms.late(&main, 9).expect("no turn runs: a late one starts");
            assert!(rooms.take_late_if_allowed("g", epoch, true).is_some());
            assert!(rooms.finish_if_idle("g", epoch, true));
        }
        assert!(rooms.late(&main, 9).is_none(), "members handing work back and forth late stop here");

        let (next, _) = rooms.start(&main);
        assert!(rooms.finish_if_idle("g", next.epoch, true));
        let epoch = rooms.late(&main, 12).expect("the user's next message allows more");
        assert!(rooms.take_late_if_allowed("g", epoch, true).is_some());
        assert!(rooms.finish_if_idle("g", epoch, true));
        assert!(rooms.stop("g").is_some());
        assert!(rooms.late(&main, 13).is_none(), "none after Stop");
        assert!(rooms.stop("other").is_none(), "no room turn ran there");
    }

    fn report(member: &str, task: &str) -> Speak {
        let report = serde_json::from_value(
            serde_json::json!({"task": task, "title": "T", "outcome": {"Ok": "done"}, "hops": 0}),
        )
        .unwrap();
        Speak { member: member.into(), why: super::super::speak::Why::Reports(vec![report]) }
    }

    fn tasks(speak: &Speak) -> Vec<String> {
        match &speak.why {
            super::super::speak::Why::Reports(reports) => reports.iter().map(|r| r.task.clone()).collect(),
            super::super::speak::Why::FollowUp(id) | super::super::speak::Why::Request(id) => vec![id.clone()],
            super::super::speak::Why::Reply(_)
            | super::super::speak::Why::Question { .. }
            | super::super::speak::Why::QuestionReply { .. }
            | super::super::speak::Why::IntakeRetry { .. }
            | super::super::speak::Why::IntakeEscalation { .. } => vec![],
        }
    }

    /// In a conversation the user's message waits for the member that speaks, goes before what waits, and drops
    /// nothing.
    #[test]
    fn a_conversation_puts_the_user_before_what_waits_and_drops_nothing() {
        let rooms = Rooms::default();
        let main = Lane::main("c");
        let request = |id: &str| Speak { member: "b".into(), why: super::super::speak::Why::Request(id.into()) };
        let epoch = rooms.speak(&main, request("r1")).expect("begins");
        assert!(rooms.speak(&main, request("r2")).is_none());
        assert_eq!(tasks(&rooms.take_speak_for_coordinator("c", epoch).expect("r1")), ["r1".to_owned()]);
        let (spawned, dropped, _) = rooms.dispatch_asks(&main, &["b".into()], Some("u1"), None, 1, true, true);
        assert!(spawned.is_none() && dropped.is_empty(), "it waits for the one speaking without dropping speaks");
        assert!(rooms.current(&main, epoch), "and doesn't end it");
        let users = rooms.pop_ready_ask("c", epoch, &HashSet::new(), true).expect("the user's turn");
        assert_eq!(users.entry_id.as_deref(), Some("u1"));
        let next = rooms.take_speak_for_coordinator("c", epoch).expect("then the request that waited");
        assert_eq!(tasks(&next), ["r2".to_owned()]);
    }

    /// A member speaking up waits for the running room turn; its reports that wait join one turn; the user's next
    /// message drops what hadn't begun, and hands it back.
    #[test]
    fn members_speak_up_after_the_running_turn_and_the_users_message_drops_them() {
        let rooms = Rooms::default();
        let main = Lane::main("g");
        let epoch = rooms.speak(&main, report("a", "t1")).expect("no turn runs: it begins");
        let first_speak = rooms.take_speak_for_coordinator("g", epoch).unwrap();
        assert_eq!(tasks(&first_speak), ["t1".to_owned()]);
        assert!(rooms.speak(&main, report("a", "t2")).is_none(), "one runs: it waits");
        assert!(rooms.speak(&main, report("a", "t3")).is_none());
        assert!(rooms.speak(&main, report("b", "t4")).is_none());
        let next = rooms.take_speak_for_coordinator("g", epoch).expect("its end starts the next");
        assert_eq!(tasks(&next), ["t2".to_owned(), "t3".to_owned()], "a's join");
        let (spawned, dropped, _) = rooms.dispatch_asks(&main, &["a".into()], Some("u1"), None, 1, true, false);
        assert!(spawned.is_none(), "existing coordinator stays running without bumping epoch");
        assert_eq!(dropped.iter().map(tasks).collect::<Vec<_>>(), [["t4".to_owned()]], "the user's message drops b's");
        assert!(rooms.current(&main, epoch), "room epoch stays intact for concurrent dispatch");
    }

    #[test]
    fn trip_pauses_late_until_user_or_stop() {
        let rooms = Rooms::default();
        let main = Lane::main("g");
        let (first, _) = rooms.start(&main);
        assert!(rooms.trip("g", Some(first.epoch)).is_some());
        assert!(rooms.is_tripped("g"));
        assert!(rooms.late(&main, 9).is_none(), "tripped rooms start no late turns");
        assert!(rooms.trip("g", Some(first.epoch)).is_none(), "already tripped");
        let (resumed, _) = rooms.start(&main);
        assert!(!rooms.is_tripped("g"));
        assert!(rooms.current(&main, resumed.epoch));
        assert!(rooms.trip("g", Some(resumed.epoch)).is_some());
        assert!(rooms.stop("g").is_some());
        assert!(!rooms.is_tripped("g"), "Stop clears the trip");
    }

    #[test]
    fn pause_chatter_cancels_active_epoch_without_tripping_and_suppresses_followup() {
        let rooms = Rooms::default();
        let main = Lane::main("g");
        let (first, _) = rooms.start(&main);
        assert!(rooms.late(&main, 10).is_none());
        assert!(rooms.pause_chatter("g"));
        assert!(!rooms.current(&main, first.epoch), "epoch bumped");
        assert!(!rooms.is_tripped("g"), "pause_chatter is not a watchdog trip");
        assert!(!rooms.is_running("g"));
        assert!(rooms.late(&main, 11).is_none(), "late turns suppressed");

        let (second, _) = rooms.start(&main);
        assert!(rooms.late(&main, 12).is_none());
        assert!(
            rooms.take_late_if_allowed("g", second.epoch, false).is_none(),
            "follow-up late turns are suppressed when allow_late_followup is false"
        );
    }

    #[test]
    fn targeted_steer_invalidates_a_queued_follow_up_with_generation_zero() {
        let rooms = Rooms::default();
        let main = Lane::main("g");
        let (epoch, _, _) = rooms.dispatch_asks(&main, &["a".into(), "b".into()], Some("u1"), None, 1, true, false);
        let epoch = epoch.expect("initial user message starts the room");
        assert!(rooms.enqueue_if_running(&main, "u2", false).is_some());
        rooms.steer_entry_targeted(&main, "u2", &["b".into()], Some(1), 2, false).expect("targeted steer is queued");

        // A due follow-up's visible notice is saved before its member turn is queued. The old hard-coded generation
        // (zero) is stale after the admin steers `b`; the next GroupTurn must carry the current generation or queue.rs
        // silently drops it and the follow-up has already been consumed.
        assert_eq!(rooms.member_gen(&main, epoch, "b"), Some(1));
        assert!(!rooms.is_member_current(&main, epoch, "b", 0));
        assert!(rooms.is_member_current(&main, epoch, "b", 1));
    }

    #[test]
    fn targeted_steer_only_bumps_target_member_gen_and_leaves_peers_current() {
        let rooms = Rooms::default();
        let main = Lane::main("g");
        let (epoch, _, _) = rooms.dispatch_asks(&main, &["a".into(), "b".into()], Some("u1"), None, 1, true, false);
        let epoch = epoch.unwrap();
        assert!(rooms.begin_member_gen("g", epoch, "a", 0));
        assert!(rooms.begin_member_gen("g", epoch, "b", 0));
        assert!(rooms.enqueue_if_running(&main, "u2", false).is_some());

        let (spawned, _, _) =
            rooms.steer_entry_targeted(&main, "u2", &["b".into()], Some(1), 2, false).expect("queued entry steered");
        assert!(spawned.is_none(), "existing coordinator wakes without epoch bump");
        assert!(rooms.is_member_current(&main, epoch, "a", 0), "non-admin peer stays current");
        assert!(!rooms.is_member_current(&main, epoch, "b", 0), "steered target old gen is invalidated");
        assert!(rooms.is_member_current(&main, epoch, "b", 1), "steered target new gen is current");
        // Stale gen=0 MemberFlight drop of `b` must not clear a newly acquired gen=1 flight.
        assert!(rooms.begin_member_gen("g", epoch, "b", 1));
        rooms.end_member_gen("g", epoch, "b", 0);
        assert_eq!(rooms.inflight_len("g"), 2, "both a(gen=0) and b(gen=1) stay in flight");
    }
}
