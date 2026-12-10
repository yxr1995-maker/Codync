//! Room turns per group: which one is current, which one runs, and the late answers and members' own words waiting
//! for one.
//!
//! A member's answer can land after the room turn that asked it stopped waiting (it ran past [`MEMBER_TIMEOUT`]).
//! Who it @-mentions gets a *late* room turn: right away when no room turn runs, or once the running one ends. A
//! message of the user's allows [`MAX_LATE_TURNS`] of them; Stop allows none until the user writes again.
//!
//! A member speaks up by itself when a report of its task or a follow-up it set comes back to the group
//! ([`super::speak`]): its turn starts the same way, right away or after the running one. The user's next message or
//! Stop drops one that hasn't started, handed back for its caller to place elsewhere.

use super::MEMBER_TIMEOUT;
use super::speak::Speak;
use crate::LockExt;
use crate::store::{Lane, now_ms};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::watch;

/// Late room turns per message of the user's, so members handing work back and forth late can't go on forever.
pub(super) const MAX_LATE_TURNS: u32 = 3;
/// A room turn to run.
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
    /// A member speaking up by itself started it.
    pub speak: Option<Speak>,
}

#[derive(Clone)]
struct RemoteActive {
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
    /// Moves with every room turn and with Stop: a turn whose epoch isn't current ends before its next speaker.
    epoch: u64,
    /// The epoch of the room turn running now.
    running: Option<u64>,
    /// User messages queued while a room turn is running, oldest first.
    queued: VecDeque<QueuedEntry>,
    /// The oldest late answer (its `seq`) no room turn has followed up yet.
    pending: Option<i64>,
    /// Late room turns since the user's last message.
    late_turns: u32,
    /// L2 watchdog (`on_group_turn` Fuse) paused automatic replies until the user writes or Stop.
    tripped: bool,
    /// Remote member currently being awaited in the foreground.
    remote: Vec<RemoteActive>,
    /// `(group, member)` keys whose room turn is in flight; one reply thread at a time.
    inflight: HashSet<String>,
    epoch_tx: watch::Sender<u64>,
    user_epoch_tx: watch::Sender<u64>,
    stop_tx: watch::Sender<u64>,
    /// Members waiting to speak up by themselves, first come first.
    speaking: VecDeque<Speak>,
}

impl Default for Room {
    fn default() -> Self {
        let (epoch_tx, _) = watch::channel(0);
        let (user_epoch_tx, _) = watch::channel(0);
        let (stop_tx, _) = watch::channel(0);
        Self {
            epoch: 0,
            running: None,
            queued: VecDeque::new(),
            pending: None,
            late_turns: 0,
            tripped: false,
            remote: Vec::new(),
            inflight: HashSet::new(),
            epoch_tx,
            user_epoch_tx,
            stop_tx,
            speaking: VecDeque::new(),
        }
    }
}

impl Room {
    fn begin(&mut self, late: Option<i64>, since: Option<i64>, speak: Option<Speak>) -> Turn {
        self.epoch += 1;
        self.running = Some(self.epoch);
        self.remote.clear();
        self.inflight.clear();
        let _ = self.epoch_tx.send(self.epoch);
        Turn { epoch: self.epoch, late, since, entry_id: None, after_seq: None, speak }
    }

    fn begin_entry(&mut self, entry_id: String, after_seq: Option<i64>) -> Turn {
        self.epoch += 1;
        self.running = Some(self.epoch);
        self.remote.clear();
        self.inflight.clear();
        let _ = self.epoch_tx.send(self.epoch);
        Turn { epoch: self.epoch, late: None, since: None, entry_id: Some(entry_id), after_seq, speak: None }
    }

    /// The late room turn for the pending late answers, while the allowance lasts.
    fn follow_up(&mut self) -> Option<Turn> {
        if self.tripped {
            self.pending = None;
            return None;
        }
        let late = self.pending.take()?;
        if self.late_turns >= MAX_LATE_TURNS {
            return None;
        }
        self.late_turns += 1;
        Some(self.begin(Some(late), None, None))
    }

    /// What runs once a room turn ended: the late answers' turn, else the next member that speaks up.
    fn next(&mut self) -> Option<Turn> {
        self.follow_up().or_else(|| {
            if self.tripped {
                return None;
            }
            let speak = self.speaking.pop_front()?;
            Some(self.begin(None, None, Some(speak)))
        })
    }
}

/// Room turns per group (keyed by its lane's chat).
pub struct Rooms {
    rooms: Mutex<HashMap<String, Room>>,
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
        Self { rooms: Mutex::default(), member_timeout: Mutex::new(timeout) }
    }
}

impl Rooms {
    /// The user wrote in `lane`: its room turn, which ends the one running there, and the members' words that hadn't
    /// started, which it drops. Marked running before it is spawned, so a late answer landing meanwhile waits for it
    /// instead of replacing it.
    pub(super) fn start(&self, lane: &Lane) -> (Turn, Vec<Speak>) {
        let mut rooms = self.rooms.locked();
        let room = rooms.entry(lane.chat.clone()).or_default();
        room.pending = None;
        room.late_turns = 0;
        room.tripped = false;
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        let dropped = room.speaking.drain(..).collect();
        (room.begin(None, None, None), dropped)
    }

    /// A bot posted into `lane` via `message_group` at `seq`: its room turn starts from that entry.
    pub(super) fn start_from(&self, lane: &Lane, seq: i64) -> (Turn, Vec<Speak>) {
        let mut rooms = self.rooms.locked();
        let room = rooms.entry(lane.chat.clone()).or_default();
        room.pending = None;
        room.late_turns = 0;
        room.tripped = false;
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        let dropped = room.speaking.drain(..).collect();
        (room.begin(None, Some(seq), None), dropped)
    }

    /// A member speaks up in `lane` by itself: its room turn to run now, or `None` when one runs (it follows as that
    /// one ends). Reports waiting for the same member there join one turn.
    pub(super) fn speak(&self, lane: &Lane, speak: Speak) -> Option<Turn> {
        let mut rooms = self.rooms.locked();
        let room = rooms.entry(lane.chat.clone()).or_default();
        if room.running.is_none() {
            return Some(room.begin(None, None, Some(speak)));
        }
        let mut speak = speak;
        for waiting in &mut room.speaking {
            speak = waiting.join(speak)?;
        }
        room.speaking.push_back(speak);
        None
    }

    /// A member's answer that @-mentions someone landed at `seq` after its room turn stopped waiting: the late
    /// room turn to run now, or `None` when one runs (it follows the answer up as it ends) or none is allowed.
    pub(super) fn late(&self, lane: &Lane, seq: i64) -> Option<Turn> {
        let mut rooms = self.rooms.locked();
        let room = rooms.entry(lane.chat.clone()).or_default();
        if room.tripped {
            return None;
        }
        room.pending = Some(room.pending.map_or(seq, |p| p.min(seq)));
        if room.running.is_some() {
            return None;
        }
        room.follow_up()
    }

    pub(crate) fn is_running(&self, group_id: &str) -> bool {
        self.rooms.locked().get(group_id).is_some_and(|room| room.running.is_some())
    }

    /// Queues `entry_id` on `lane` if a room turn is currently running, dropping any unstarted member speaks/follow-ups;
    /// returns `None` if the room is idle.
    pub(super) fn enqueue_if_running(&self, lane: &Lane, entry_id: &str) -> Option<Vec<Speak>> {
        let mut rooms = self.rooms.locked();
        let room = rooms.get_mut(&lane.chat)?;
        if room.running.is_none() {
            return None;
        }
        if !room.queued.iter().any(|q| q.entry_id == entry_id) {
            room.queued.push_back(QueuedEntry { entry_id: entry_id.to_owned(), lane: lane.clone() });
        }
        Some(room.speaking.drain(..).collect())
    }

    /// Promotes a queued entry to run immediately on `lane`, superseding the active room turn.
    pub(super) fn steer_entry(&self, lane: &Lane, entry_id: &str, after_seq: Option<i64>) -> Option<(Turn, Vec<Speak>)> {
        let mut rooms = self.rooms.locked();
        let room = rooms.get_mut(&lane.chat)?;
        let pos = room.queued.iter().position(|q| q.entry_id == entry_id && &q.lane == lane)?;
        room.queued.remove(pos);
        room.pending = None;
        room.late_turns = 0;
        room.tripped = false;
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        let dropped = room.speaking.drain(..).collect();
        Some((room.begin_entry(entry_id.to_owned(), after_seq), dropped))
    }

    /// Removes a queued entry before it runs.
    pub(super) fn unqueue_entry(&self, group_id: &str, entry_id: &str) -> bool {
        let mut rooms = self.rooms.locked();
        let Some(room) = rooms.get_mut(group_id) else {
            return false;
        };
        let Some(pos) = room.queued.iter().position(|q| q.entry_id == entry_id) else {
            return false;
        };
        room.queued.remove(pos);
        true
    }

    /// `epoch`'s room turn ended: the next queued user turn or late room turn that follows up, if any.
    #[cfg_attr(not(test), allow(dead_code, reason = "test-only convenience wrapper"))]
    pub(super) fn ended(&self, lane: &Lane, epoch: u64) -> Option<Turn> {
        self.ended_at(lane, epoch, None)
    }

    pub(super) fn ended_at(&self, lane: &Lane, epoch: u64, after_seq: Option<i64>) -> Option<Turn> {
        self.ended_at_with_followup(lane, epoch, after_seq, true)
    }

    pub(super) fn ended_at_with_followup(
        &self,
        lane: &Lane,
        epoch: u64,
        after_seq: Option<i64>,
        allow_late_followup: bool,
    ) -> Option<Turn> {
        let mut rooms = self.rooms.locked();
        let room = rooms.get_mut(&lane.chat)?;
        if room.running != Some(epoch) {
            return None;
        }
        room.running = None;
        room.remote.clear();
        room.inflight.clear();
        if !room.tripped
            && let Some(pos) = room.queued.iter().position(|q| &q.lane == lane)
            && let Some(next) = room.queued.remove(pos)
        {
            room.pending = None;
            room.late_turns = 0;
            let next_user = *room.user_epoch_tx.borrow() + 1;
            let _ = room.user_epoch_tx.send(next_user);
            return Some(room.begin_entry(next.entry_id, after_seq));
        }
        if !allow_late_followup {
            room.pending = None;
            return None;
        }
        room.next()
    }

    pub fn current(&self, lane: &Lane, epoch: u64) -> bool {
        self.rooms.locked().get(&lane.chat).is_some_and(|room| room.epoch == epoch)
    }

    /// Reserves one member's slot in the current epoch. A stale epoch or a duplicate is rejected.
    pub(super) fn begin_member(&self, group: &str, epoch: u64, member: &str) -> bool {
        self.rooms
            .locked()
            .get_mut(group)
            .is_some_and(|room| room.epoch == epoch && room.inflight.insert(format!("{group}\0{member}")))
    }

    /// Releases a member's slot for `epoch`, even after its turn was cancelled or timed out.
    pub(super) fn end_member(&self, group: &str, epoch: u64, member: &str) {
        if let Some(room) = self.rooms.locked().get_mut(group)
            && room.epoch == epoch
        {
            room.inflight.remove(&format!("{group}\0{member}"));
        }
    }

    pub(super) fn clear_inflight(&self, group: &str) {
        if let Some(room) = self.rooms.locked().get_mut(group) {
            room.inflight.clear();
        }
    }

    pub(super) fn inflight_len(&self, group: &str) -> usize {
        self.rooms.locked().get(group).map_or(0, |room| room.inflight.len())
    }

    /// Stop in `group`: ends its room turn, clears a watchdog trip, and late answers start none until the user
    /// writes again; the queued user entries and members' words that hadn't started are dropped and handed back.
    #[cfg_attr(not(test), allow(dead_code, reason = "test-only convenience wrapper"))]
    pub(super) fn stop(&self, group: &str) -> Option<Vec<Speak>> {
        self.stop_and_drain(group).map(|(_, dropped)| dropped)
    }

    pub(super) fn stop_and_drain(&self, group: &str) -> Option<(Vec<String>, Vec<Speak>)> {
        let mut rooms = self.rooms.locked();
        let room = rooms.get_mut(group)?;
        let drained = room.queued.drain(..).map(|q| q.entry_id).collect();
        room.epoch += 1;
        room.running = None;
        room.remote.clear();
        room.inflight.clear();
        room.pending = None;
        room.late_turns = MAX_LATE_TURNS;
        room.tripped = false;
        let _ = room.epoch_tx.send(room.epoch);
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        let next_stop = *room.stop_tx.borrow() + 1;
        let _ = room.stop_tx.send(next_stop);
        let dropped = room.speaking.drain(..).collect();
        Some((drained, dropped))
    }

    /// L2 `on_group_turn` Fuse: pause further automatic replies until the user writes or Stop.
    /// Returns the cancelled epoch and any waiting speaks, or `None` when already superseded / tripped.
    pub(super) fn trip(&self, group: &str, expected_epoch: Option<u64>) -> Option<(u64, Vec<Speak>)> {
        let mut rooms = self.rooms.locked();
        let room = rooms.get_mut(group)?;
        if room.tripped || expected_epoch.is_some_and(|epoch| room.epoch != epoch) {
            return None;
        }
        let cancelled_epoch = room.epoch;
        room.tripped = true;
        room.epoch += 1;
        room.running = None;
        room.remote.clear();
        room.inflight.clear();
        room.pending = None;
        room.late_turns = MAX_LATE_TURNS;
        let _ = room.epoch_tx.send(room.epoch);
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        let next_stop = *room.stop_tx.borrow() + 1;
        let _ = room.stop_tx.send(next_stop);
        let dropped = room.speaking.drain(..).collect();
        Some((cancelled_epoch, dropped))
    }

    pub fn is_tripped(&self, group: &str) -> bool {
        self.rooms.locked().get(group).is_some_and(|room| room.tripped)
    }

    /// Pauses ongoing automatic group chatter (`chatPaused: true`) without tripping the watchdog
    /// or cancelling queued user messages: bumps epoch, clears active room state, and suppresses late turns.
    pub(super) fn pause_chatter(&self, group: &str) -> bool {
        let mut rooms = self.rooms.locked();
        let Some(room) = rooms.get_mut(group) else { return false };
        room.epoch += 1;
        room.running = None;
        room.remote.clear();
        room.inflight.clear();
        room.pending = None;
        room.late_turns = MAX_LATE_TURNS;
        let _ = room.epoch_tx.send(room.epoch);
        let next_user = *room.user_epoch_tx.borrow() + 1;
        let _ = room.user_epoch_tx.send(next_user);
        let next_stop = *room.stop_tx.borrow() + 1;
        let _ = room.stop_tx.send(next_stop);
        true
    }

    pub(super) fn clear_trip(&self, group: &str) {
        if let Some(room) = self.rooms.locked().get_mut(group) {
            room.tripped = false;
        }
    }

    pub(super) fn set_remote(&self, group: &str, epoch: u64, member: &str, activity: &str) {
        let mut rooms = self.rooms.locked();
        let room = rooms.entry(group.to_owned()).or_default();
        if room.epoch != epoch {
            return;
        }
        if let Some(active) = room.remote.iter_mut().find(|r| r.epoch == epoch && r.member == member) {
            activity.clone_into(&mut active.activity);
            return;
        }
        room.remote.push(RemoteActive {
            epoch,
            member: member.to_owned(),
            activity: activity.to_owned(),
            started_at: now_ms(),
        });
    }

    pub(super) fn clear_remote(&self, group: &str, epoch: u64, member: &str) {
        let mut rooms = self.rooms.locked();
        if let Some(room) = rooms.get_mut(group)
            && let Some(pos) = room.remote.iter().position(|r| r.epoch == epoch && r.member == member)
        {
            room.remote.remove(pos);
        }
    }

    pub(crate) fn remote_runtime(&self, group: &str) -> Option<(String, String, i64)> {
        let rooms = self.rooms.locked();
        let active = rooms.get(group)?.remote.iter().max_by_key(|r| r.started_at)?;
        Some((active.member.clone(), active.activity.clone(), active.started_at))
    }

    pub(super) fn member_timeout(&self) -> Duration {
        *self.member_timeout.locked()
    }

    #[cfg(test)]
    pub(super) fn set_member_timeout(&self, timeout: Duration) {
        *self.member_timeout.locked() = timeout;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let follow_up = rooms.ended(&main, first.epoch).expect("its end follows the late answers up");
        assert_eq!(follow_up.late, Some(5), "from the oldest one");
        assert!(rooms.ended(&main, first.epoch).is_none(), "an old turn ending changes nothing");
        assert!(rooms.ended(&main, follow_up.epoch).is_none(), "nothing landed meanwhile");

        for _ in 1..MAX_LATE_TURNS {
            let late = rooms.late(&main, 9).expect("no turn runs: a late one starts");
            assert!(rooms.ended(&main, late.epoch).is_none());
        }
        assert!(rooms.late(&main, 9).is_none(), "members handing work back and forth late stop here");

        let (next, _) = rooms.start(&main);
        assert!(rooms.ended(&main, next.epoch).is_none());
        let late = rooms.late(&main, 12).expect("the user's next message allows more");
        assert!(rooms.ended(&main, late.epoch).is_none());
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
            super::super::speak::Why::FollowUp(id) => vec![id.clone()],
        }
    }

    /// A member speaking up waits for the running room turn; its reports that wait join one turn; the user's next
    /// message drops what hadn't begun, and hands it back.
    #[test]
    fn members_speak_up_after_the_running_turn_and_the_users_message_drops_them() {
        let rooms = Rooms::default();
        let main = Lane::main("g");
        let now = rooms.speak(&main, report("a", "t1")).expect("no turn runs: it begins");
        assert_eq!(now.speak.as_ref().map(tasks), Some(vec!["t1".to_owned()]));
        assert!(rooms.speak(&main, report("a", "t2")).is_none(), "one runs: it waits");
        assert!(rooms.speak(&main, report("a", "t3")).is_none());
        assert!(rooms.speak(&main, report("b", "t4")).is_none());
        let next = rooms.ended(&main, now.epoch).expect("its end starts the next");
        assert_eq!(next.speak.as_ref().map(tasks), Some(vec!["t2".to_owned(), "t3".to_owned()]), "a's join");
        let (_, dropped) = rooms.start(&main);
        assert_eq!(dropped.iter().map(tasks).collect::<Vec<_>>(), [["t4".to_owned()]], "the user's message drops b's");
        assert!(!rooms.current(&main, next.epoch), "and ends the running one");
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
            rooms.ended_at_with_followup(&main, second.epoch, None, false).is_none(),
            "follow-up late turns are suppressed when allow_late_followup is false"
        );
    }
}
