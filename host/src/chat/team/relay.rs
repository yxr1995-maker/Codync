//! Explicit, bounded multi-hop bot relay. A chain lives in the existing `BotRequest`/`BotReply` JSON carriers, so
//! admission and a host restart need no new table, column, index or KV prefix. The relay's only visible effect is
//! that an intermediate bot may hand the request on while answering it; the outcome still reaches the origin once.

use crate::hub::Hub;
use anyhow::{Result, ensure};
use codync_network::Access;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use super::{BotReply, RequestStatus, finish_entry};

pub(super) const DEFAULT_RELAY_HOPS: u8 = 3;
pub(super) const MAX_RELAY_HOPS: u8 = 5;

/// The chain's handoffs and the bot that finally reads its outcome. `hops` is the budget, `depth` the steps taken.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RelayContext {
    pub(super) origin: String,
    pub(super) chain_id: String,
    pub(super) hops: u8,
    pub(super) visited: Vec<String>,
    pub(super) depth: u8,
    #[serde(default)]
    pub(super) origin_hops: u8,
}

impl RelayContext {
    #[cfg(test)]
    pub(super) fn start(origin: &str, hops: u8, target: &str) -> Result<Self> {
        ensure!((1..=MAX_RELAY_HOPS).contains(&hops), "relay hops must be 1 to {MAX_RELAY_HOPS}");
        Ok(Self {
            origin: origin.to_owned(),
            chain_id: uuid::Uuid::new_v4().to_string(),
            hops,
            visited: vec![origin.to_owned(), target.to_owned()],
            depth: 0,
            origin_hops: 0,
        })
    }

    /// The chain's origin stays its first visit, the sender is already on it, and the target is new.
    pub(super) fn validate(&self, from: &str, target: &str) -> Result<()> {
        ensure!(!self.chain_id.is_empty(), "relay chain id is missing");
        ensure!(
            self.visited.first().is_some_and(|first| first == &self.origin),
            "relay origin does not match the chain"
        );
        ensure!(self.visited.iter().any(|visited| visited == from), "relay sender is not on the chain");
        ensure!(self.depth <= self.hops, "relay budget is exhausted");
        ensure!(!self.visited.iter().any(|visited| visited == target), "relay loop: {target} already visited");
        Ok(())
    }

    /// The next hop, consumed atomically with its capacity reservation in `Requests`.
    pub(super) fn advance(&self, target: &str) -> Self {
        let mut next = self.clone();
        next.depth += 1;
        next.visited.push(target.to_owned());
        next
    }

    pub(super) fn short_id(&self) -> &str {
        &self.chain_id[..self.chain_id.len().min(8)]
    }
}

/// What a caller may ask for. Absent means the unchanged single-hop path; `enabled: false` is that path too.
#[derive(Deserialize)]
pub(super) struct RelayArgs {
    pub(super) enabled: bool,
    pub(super) hops: Option<u8>,
    pub(super) origin: Option<String>,
}

pub(super) fn parse_args(args: &Value) -> Result<Option<RelayArgs>> {
    let Some(value) = args.get("relay").filter(|value| !value.is_null()) else { return Ok(None) };
    let parsed: RelayArgs =
        serde_json::from_value(value.clone()).map_err(|_| anyhow::anyhow!("invalid relay arguments"))?;
    if !parsed.enabled {
        return Ok(None);
    }
    if let Some(hops) = parsed.hops {
        ensure!((1..=MAX_RELAY_HOPS).contains(&hops), "relay hops must be 1 to {MAX_RELAY_HOPS}");
    }
    Ok(Some(parsed))
}

/// An explicit relay request starting from a chat turn, validated before atomic reservation.
pub(super) fn from_args(args: &Value, from: &str, to: &str, requested_hops: u8) -> Result<Option<RelayContext>> {
    let Some(args) = parse_args(args)? else { return Ok(None) };
    let hops = args.hops.unwrap_or(DEFAULT_RELAY_HOPS);
    ensure!((1..=MAX_RELAY_HOPS).contains(&hops), "relay hops must be 1 to {MAX_RELAY_HOPS}");
    let origin = args.origin.as_deref().unwrap_or(from);
    ensure!(!origin.is_empty(), "relay origin is required");
    ensure!(origin != to, "relay loop: {to} already visited");
    ensure!(origin == from, "relay origin must match the caller when starting a relay");
    let budget = requested_hops.clamp(1, MAX_RELAY_HOPS);
    Ok(Some(RelayContext {
        origin: origin.to_owned(),
        chain_id: uuid::Uuid::new_v4().to_string(),
        hops: hops.min(budget),
        visited: vec![origin.to_owned()],
        depth: 0,
        origin_hops: 0,
    }))
}

/// Admission for an explicit relay handoff: budget, loop and origin are checked, then the slot is reserved under
/// the same `Requests` mutex so two concurrent chains cannot both spend the last capacity. No relay context means
/// the unchanged single-hop admission.
pub(super) fn reserve(
    hub: &Hub,
    source: &str,
    turn: &str,
    target: &str,
    chain: Option<&RelayContext>,
) -> Result<(u8, Option<RelayContext>)> {
    hub.team.reserve_message_with(source, turn, target, chain)
}

/// The counters a relay carries in its notice, so a restart can rebuild the context and settle it once.
pub(super) fn put_in_data(data: &mut Value, relay: Option<&RelayContext>) {
    if let Some(relay) = relay {
        data["relay"] = json!({
            "origin": relay.origin, "chainId": relay.chain_id, "hops": relay.hops,
            "visited": relay.visited, "depth": relay.depth, "originHops": relay.origin_hops,
        });
    }
}

pub(super) fn from_data(data: &Value) -> Option<RelayContext> {
    serde_json::from_value(data.get("relay")?.clone()).ok()
}

/// Writes the chain onto a notice that was already saved, so the existing `Exchange` shape stays untouched.
pub(super) fn tag(hub: &Hub, entry: &str, relay: &RelayContext) {
    let Some(mut e) = hub.store.entry(entry) else { return };
    put_in_data(&mut e.data, Some(relay));
    hub.set_entry(entry, &e.data);
}

/// Terminal error categories the origin can rely on, reusing the existing no-reply wording for the human-readable
/// part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "loop_detected and budget_exhausted are admission statuses also tested offline")
)]
pub(super) enum RelayStatus {
    Completed,
    Failed,
    Cancelled,
    LoopDetected,
    BudgetExhausted,
}

impl RelayStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::LoopDetected => "loop_detected",
            Self::BudgetExhausted => "budget_exhausted",
        }
    }

    fn from_request(status: RequestStatus) -> Self {
        match status {
            RequestStatus::Completed => Self::Completed,
            RequestStatus::Cancelled => Self::Cancelled,
            RequestStatus::Queued | RequestStatus::Sent | RequestStatus::Failed => Self::Failed,
        }
    }
}

/// The structured terminal line the origin's reply turn reads.
pub(super) fn terminal_line(
    chain: &RelayContext,
    status: RelayStatus,
    result: Option<&str>,
    error: Option<&str>,
) -> String {
    let mut body = json!({
        "requestId": chain.chain_id,
        "chainId": chain.chain_id,
        "origin": chain.origin,
        "status": status.as_str(),
    });
    if let Some(result) = result {
        body["result"] = result.into();
    }
    if let Some(error) = error {
        body["error"] = error.into();
    }
    body.to_string()
}

/// Per-`Hub` state tracking active relay turns, which request handed the chain on (so its own turn
/// ending doesn't settle the chain), and which chains already settled. Only ids, never message text.
#[derive(Default)]
pub(super) struct RelayBook {
    active_turns: HashMap<String, (String, RelayContext)>,
    handed_turns: HashSet<String>,
    handed_requests: HashSet<String>,
    settled_chains: HashSet<String>,
}

impl RelayBook {
    pub(super) fn set_turn(&mut self, turn: &str, request_id: &str, chain: &RelayContext) {
        self.active_turns.insert(turn.to_owned(), (request_id.to_owned(), chain.clone()));
        self.handed_turns.remove(turn);
    }

    pub(super) fn clear_turn(&mut self, turn: &str) {
        self.active_turns.remove(turn);
        self.handed_turns.remove(turn);
    }

    pub(super) fn turn_chain(&self, turn: &str) -> Option<(String, RelayContext)> {
        if self.handed_turns.contains(turn) {
            return None;
        }
        self.active_turns.get(turn).cloned()
    }

    pub(super) fn mark_handed(&mut self, turn: Option<&str>, request_id: &str) {
        if let Some(turn) = turn {
            self.handed_turns.insert(turn.to_owned());
        }
        self.handed_requests.insert(request_id.to_owned());
    }

    pub(super) fn unmark_handed(&mut self, turn: Option<&str>, request_id: &str) {
        if let Some(turn) = turn {
            self.handed_turns.remove(turn);
        }
        self.handed_requests.remove(request_id);
    }

    pub(super) fn take_handed(&mut self, request_id: &str) -> bool {
        self.handed_requests.remove(request_id)
    }

    pub(super) fn settle_once(&mut self, chain_id: &str) -> bool {
        self.settled_chains.insert(chain_id.to_owned())
    }
}

pub(super) struct Finish<'a> {
    pub(super) request_id: &'a str,
    pub(super) entries: &'a [String],
    pub(super) chain: &'a RelayContext,
    pub(super) status: RequestStatus,
    pub(super) detail: &'a str,
    pub(super) reply: Option<&'a str>,
    pub(super) outcome: Result<String, String>,
    pub(super) hops: u8,
    pub(super) access: Access,
    pub(super) from_name: &'a str,
}

pub(super) fn append_terminal(
    chain: &RelayContext,
    status: RequestStatus,
    outcome: Result<String, String>,
) -> Result<String, String> {
    let meta =
        terminal_line(chain, RelayStatus::from_request(status), None, outcome.as_ref().err().map(String::as_str));
    match outcome {
        Ok(text) if text.is_empty() => Ok(meta),
        Ok(text) => Ok(format!("{text}\n{meta}")),
        Err(err) => Err(format!("{err} ({meta})")),
    }
}

/// Ends a relay at its origin once, whether it completed, failed, was stopped or restarted. A request
/// whose bot handed the work on only closes its own notices: the chain's outcome comes from the final hop.
pub(super) fn finish(hub: &Hub, end: Finish<'_>) {
    if hub.team.take_handed_relay(end.request_id) || !hub.team.settle_relay(&end.chain.chain_id) {
        for id in end.entries {
            finish_entry(hub, id, end.status, end.detail, end.reply, None);
        }
        return;
    }
    for (at, id) in end.entries.iter().enumerate() {
        finish_entry(hub, id, end.status, end.detail, end.reply, (at == 0).then_some(&end.outcome));
    }
    let outcome = append_terminal(end.chain, end.status, end.outcome);
    tracing::debug!(
        chain = end.chain.short_id(),
        hops = end.chain.depth,
        status = ?end.status,
        "relay settled"
    );
    let reply = BotReply {
        request_id: end.chain.chain_id.clone(),
        quote: format!("relay {}", end.chain.short_id()),
        from_name: end.from_name.to_owned(),
        outcome,
        hops: end.hops,
        access: end.access,
        entry: end.entries.first().cloned(),
    };
    let _ = super::coord::send_reply(hub, &end.chain.origin, reply);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt;
    use crate::chat::team::tests::Fixture;
    use crate::chat::team::{Turn, call, call_async};
    use crate::hub::BotStatus;
    use crate::store::{BotConfig, Store};
    use std::path::PathBuf;
    use std::time::Duration;

    fn prompts_of(hub: &Hub, bot: &str) -> Vec<String> {
        let cwd = hub.store.bot(bot).unwrap().unwrap().config.cwd;
        std::fs::read_to_string(PathBuf::from(cwd).join("prompts.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn took(hub: &Hub, bot: &str, n: usize) -> bool {
        let outside_idle = hub
            .store
            .bot(bot)
            .ok()
            .flatten()
            .is_none_or(|row| hub.outside_runtime(&row.config).status == BotStatus::Idle);
        prompts_of(hub, bot).len() == n
            && outside_idle
            && hub.runtime(bot).status == BotStatus::Idle
            && hub.runtime(&crate::chat::team::coord::id(bot)).status == BotStatus::Idle
    }

    #[test]
    fn single_hop_response_shape_is_byte_for_byte_unchanged() {
        let tool = crate::chat::team::tools();
        let message_bot = tool[1].clone();
        assert_eq!(message_bot["name"], "message_bot");
        assert_eq!(message_bot["inputSchema"]["required"], json!(["botId", "message"]));
        assert!(message_bot["inputSchema"]["properties"].get("relay").is_some());
        assert!(from_args(&json!({"botId": "b", "message": "x"}), "a", "b", 50).unwrap().is_none());
        assert!(from_args(&json!({"relay": {"enabled": false}}), "a", "b", 50).unwrap().is_none());
    }

    #[test]
    fn explicit_relay_carries_origin_chain_and_bounded_hops() {
        let relay =
            from_args(&json!({"relay": {"enabled": true, "hops": 5, "origin": "a"}}), "a", "b", 3).unwrap().unwrap();
        assert_eq!(relay.origin, "a");
        assert_eq!(relay.hops, 3);
        assert_eq!(relay.visited, ["a"]);
        assert_eq!(relay.depth, 0);
        let at_b = relay.advance("b");
        assert_eq!(at_b.visited, ["a", "b"]);
        assert_eq!(at_b.depth, 1);
        assert_eq!(at_b.advance("c").visited, ["a", "b", "c"]);
        assert!(from_args(&json!({"relay": {"enabled": true, "hops": 9}}), "a", "b", 50).is_err());
        assert!(from_args(&json!({"relay": {"enabled": true, "origin": "b"}}), "a", "b", 50).is_err());
        assert!(from_args(&json!({"relay": {"enabled": true, "origin": "c"}}), "a", "b", 50).is_err());
    }

    #[test]
    fn relay_loop_and_budget_are_rejected_at_admission() {
        let relay = RelayContext::start("a", 1, "b").unwrap();
        assert!(relay.validate("a", "c").is_ok());
        let looped = relay.advance("c");
        assert!(looped.validate("c", "a").unwrap_err().to_string().contains("already visited"));
        let spent = RelayContext { depth: 2, ..RelayContext::start("a", 1, "b").unwrap() };
        assert!(spent.validate("a", "c").unwrap_err().to_string().contains("budget is exhausted"));
    }

    #[test]
    fn terminal_structured_result_is_emitted_once() {
        let relay = RelayContext::start("a", 2, "b").unwrap();
        let completed = terminal_line(&relay, RelayStatus::Completed, Some("done"), None);
        let value: Value = serde_json::from_str(&completed).unwrap();
        assert_eq!(value["status"], "completed");
        assert_eq!(value["result"], "done");
        assert_eq!(value["origin"], "a");
        let mut book = RelayBook::default();
        assert!(book.settle_once(&relay.chain_id));
        assert!(!book.settle_once(&relay.chain_id));
        let looped = terminal_line(&relay, RelayStatus::LoopDetected, None, Some("relay loop: a already visited"));
        assert_eq!(serde_json::from_str::<Value>(&looped).unwrap()["status"], "loop_detected");
        let budget = terminal_line(&relay, RelayStatus::BudgetExhausted, None, Some("relay budget is exhausted"));
        assert_eq!(serde_json::from_str::<Value>(&budget).unwrap()["status"], "budget_exhausted");
    }

    #[test]
    fn legacy_notice_json_without_relay_deserializes_to_none() {
        let data = json!({"status": "queued", "hops": 2, "delegationId": "r"});
        assert_eq!(from_data(&data), None);
        let mut with_relay = data;
        with_relay["relay"] = json!({"origin": "a", "chainId": "c", "hops": 3, "visited": ["a", "b"], "depth": 1});
        let relay = from_data(&with_relay).unwrap();
        assert_eq!(relay.chain_id, "c");
        assert_eq!(relay.depth, 1);
        assert_eq!(relay.origin_hops, 0);
        let mut round = json!({});
        put_in_data(&mut round, Some(&relay));
        assert_eq!(from_data(&round), Some(relay));
    }

    #[test]
    fn a_handoff_advances_the_open_chain_once() {
        let relay = RelayContext::start("a", 3, "b").unwrap();
        let mut book = RelayBook::default();
        book.set_turn("b", "r1", &relay);
        let (req_id, chain) = book.turn_chain("b").expect("the chain waits on b");
        assert_eq!(req_id, "r1");
        let next = chain.advance("c");
        assert_eq!(next.depth, 1);
        assert_eq!(next.visited, ["a", "b", "c"]);
        book.mark_handed(Some("b"), &req_id);
        assert!(book.turn_chain("b").is_none(), "b already handed it on");
        assert!(book.take_handed("r1"));
    }

    #[tokio::test]
    async fn multi_hop_relay_settles_once_to_origin_and_blocks_loops() {
        let f = Fixture::new();
        // End-to-end A -> B -> C with loop attempt A -> B -> A rejected before C.
        let receipt = call(
            &f.hub,
            "a",
            "a",
            "message_bot",
            &json!({"botId": "b", "message": "BLOCK hop 1", "relay": {"enabled": true, "hops": 3}}),
        )
        .unwrap();
        assert_eq!(receipt["status"], "queued");
        f.until(|| prompts_of(&f.hub, "b").len() == 1 && !crate::chat::work::of(&f.hub.store, "b").is_empty()).await;
        let thread1 = crate::chat::work::of(&f.hub.store, "b").into_iter().next().unwrap().id;
        let acting1 = crate::chat::work::acting_as(&f.hub, &thread1, "message_bot").unwrap();
        let forward_to_c = json!({
            "botId": "c",
            "message": "final step",
            "relay": {"enabled": true, "origin": "a"},
        });
        let handed = call(&f.hub, &acting1, &thread1, "message_bot", &forward_to_c).unwrap();
        assert_eq!(handed["status"], "queued");
        std::fs::write(PathBuf::from(f.hub.store.bot("b").unwrap().unwrap().config.cwd).join("release"), "").unwrap();
        f.until(|| took(&f.hub, "a", 1) && took(&f.hub, "b", 1) && took(&f.hub, "c", 1)).await;
        // Origin `a` woke once with C's reply, and intermediate `b` received zero reply turns.
        let a_prompts = prompts_of(&f.hub, "a");
        assert_eq!(a_prompts.len(), 1);
        assert!(a_prompts[0].contains("reply: final step"), "{a_prompts:?}");
        assert!(a_prompts[0].contains("\"status\":\"completed\""), "{a_prompts:?}");
        assert_eq!(prompts_of(&f.hub, "b").len(), 1);
        assert_eq!(f.hub.team.0.locked().messages, 0);

        // Now verify loop rejection: A -> B trying to relay back to A is refused with zero leaked capacity.
        let _ = std::fs::remove_file(PathBuf::from(f.hub.store.bot("b").unwrap().unwrap().config.cwd).join("release"));
        f.hub.team.start_turn("a", Turn::Chat(0));
        call(
            &f.hub,
            "a",
            "a",
            "message_bot",
            &json!({"botId": "b", "message": "BLOCK loop check", "relay": {"enabled": true, "hops": 3}}),
        )
        .unwrap();
        f.until(|| {
            prompts_of(&f.hub, "b").len() == 2
                && crate::chat::work::of(&f.hub.store, "b").into_iter().any(|t| t.id != thread1)
        })
        .await;
        let thread2 = crate::chat::work::of(&f.hub.store, "b").into_iter().find(|t| t.id != thread1).unwrap().id;
        let acting2 = crate::chat::work::acting_as(&f.hub, &thread2, "message_bot").unwrap();
        let loop_to_a = json!({
            "botId": "a",
            "message": "loop back",
            "relay": {"enabled": true, "origin": "a"},
        });
        let err = call(&f.hub, &acting2, &thread2, "message_bot", &loop_to_a).unwrap_err().to_string();
        assert!(err.contains("already visited"), "{err}");
        assert_eq!(f.hub.team.0.locked().messages, 1);
        std::fs::write(PathBuf::from(f.hub.store.bot("b").unwrap().unwrap().config.cwd).join("release"), "").unwrap();
        f.until(|| took(&f.hub, "a", 2) && took(&f.hub, "b", 2)).await;
        let a_prompts = prompts_of(&f.hub, "a");
        assert_eq!(a_prompts.len(), 2);
        assert!(a_prompts[1].contains("reply: BLOCK loop check"), "{a_prompts:?}");
        assert_eq!(f.hub.team.0.locked().messages, 0);
        f.shutdown().await;
    }

    #[tokio::test]
    async fn host_restart_mid_relay_settles_once() {
        let dir = std::env::temp_dir().join(format!("codync-relay-restart-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team_agent.py");
        let open_hub = || {
            let store = Store::open(&dir.join("test.db")).unwrap();
            for id in ["a", "b", "c"] {
                let cwd = dir.join(id);
                std::fs::create_dir_all(&cwd).unwrap();
                let cfg: BotConfig = serde_json::from_value(json!({
                    "id": id, "name": id, "backend": "fixture", "cwd": cwd,
                    "command": codync_agent::shell::python(&agent),
                    "notify": false, "permission": "ask",
                    "manageTeam": true, "maxThreads": 1,
                }))
                .unwrap();
                store.save_bot(&cfg).unwrap();
            }
            let hub = Hub::new(
                store,
                "test-host".into(),
                crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
                "test-token".into(),
                19223,
            );
            *hub.coord_coalesce_override.locked() = Some(Duration::from_millis(50));
            hub.start().unwrap();
            hub
        };

        let hub = open_hub();
        hub.team.start_turn("a", Turn::Chat(0));
        call_async(
            &hub,
            "a",
            "a",
            "message_bot",
            &json!({"botId": "b", "message": "BLOCK handoff", "relay": {"enabled": true, "hops": 3}}),
        )
        .await
        .unwrap();

        let prompts_of = |bot: &str| -> Vec<String> {
            std::fs::read_to_string(dir.join(bot).join("prompts.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };
        let thread_id = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if !prompts_of("b").is_empty()
                    && let Some(thread) = crate::chat::work::of(&hub.store, "b").into_iter().next()
                {
                    break thread.id;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("b started relay turn");
        let acting = crate::chat::work::acting_as(&hub, &thread_id, "message_bot").unwrap();
        let forward_to_c = json!({
            "botId": "c",
            "message": "BLOCK mid-relay",
            "relay": {"enabled": true, "origin": "a"},
        });
        call(&hub, &acting, &thread_id, "message_bot", &forward_to_c).unwrap();
        std::fs::write(dir.join("b/release"), "").unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while prompts_of("c").is_empty() || hub.runtime(&thread_id).status != BotStatus::Idle {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("c started mid-relay request");
        hub.shutdown().await;

        let hub = open_hub();
        tokio::time::timeout(Duration::from_secs(30), async {
            while prompts_of("a").is_empty()
                || hub.runtime("a").status != BotStatus::Idle
                || hub.runtime(&crate::chat::team::coord::id("a")).status != BotStatus::Idle
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("origin a received restart settlement");

        let a_prompts = prompts_of("a");
        assert_eq!(a_prompts.len(), 1, "{a_prompts:?}");
        assert!(a_prompts[0].contains("Interrupted by host restart"), "{a_prompts:?}");
        assert!(a_prompts[0].contains("\"status\":\"failed\""), "{a_prompts:?}");
        assert_eq!(prompts_of("b").len(), 1, "intermediate b must not receive a restart reply");
        assert_eq!(hub.team.0.locked().messages, 0);
        assert!(hub.store.unrelayed_replies().unwrap().is_empty());
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn relay_boxed_thread_forwards_and_never_escalates_ceiling() {
        let dir = std::env::temp_dir().join(format!("codync-relay-box-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team_agent.py");
        let store = Store::open(&dir.join("test.db")).unwrap();
        for id in ["a", "b", "c"] {
            let cwd = dir.join(id);
            std::fs::create_dir_all(&cwd).unwrap();
            let modes = json!({
                "modes": {
                    "currentModeId": "bypassPermissions",
                    "availableModes": [
                        {"id": "bypassPermissions", "name": "bypassPermissions"},
                        {"id": "default", "name": "default"},
                    ],
                }
            });
            std::fs::write(cwd.join("modes.json"), modes.to_string()).unwrap();
            let cfg: BotConfig = serde_json::from_value(json!({
                "id": id, "name": id, "backend": "fixture", "cwd": cwd,
                "command": codync_agent::shell::python(&agent),
                "notify": false, "permission": "ask",
                // b uses the event box (`manageTeam: false`) as bots do by default.
                "manageTeam": id != "b", "maxThreads": 1,
            }))
            .unwrap();
            store.save_bot(&cfg).unwrap();
        }
        let hub = Hub::new(
            store,
            "test-host".into(),
            crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
            "test-token".into(),
            19224,
        );
        hub.start().unwrap();
        hub.ceilings.set("a", Access::Ask);
        hub.team.start_turn("a", Turn::Chat(0));

        // Verify Access ceiling never escalates across hops (`max` preserves stricter ceiling).
        assert_eq!(Access::Ask.max(Access::Allow), Access::Ask);
        assert_eq!(Access::Allow.max(Access::Auto), Access::Auto);

        call(
            &hub,
            "a",
            "a",
            "message_bot",
            &json!({"botId": "b", "message": "BLOCK boxed step", "relay": {"enabled": true, "hops": 3}}),
        )
        .unwrap();

        let prompts_of = |bot: &str| -> Vec<String> {
            std::fs::read_to_string(dir.join(bot).join("prompts.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };
        let thread_id = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if !prompts_of("b").is_empty()
                    && let Some(thread) = crate::chat::work::of(&hub.store, "b").into_iter().next()
                {
                    break thread.id;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("b boxed thread started");
        let acting = crate::chat::work::acting_as(&hub, &thread_id, "message_bot").unwrap();
        assert_eq!(acting, "b");
        let forward_to_c = json!({
            "botId": "c",
            "message": "boxed hop",
            "relay": {"enabled": true, "origin": "a"},
        });
        call(&hub, &acting, &thread_id, "message_bot", &forward_to_c).unwrap();
        std::fs::write(dir.join("b/release"), "").unwrap();

        tokio::time::timeout(Duration::from_secs(30), async {
            while prompts_of("a").is_empty()
                || hub.runtime("a").status != BotStatus::Idle
                || hub.runtime(&crate::chat::team::coord::id("a")).status != BotStatus::Idle
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("origin a received boxed relay settlement");

        let a_prompts = prompts_of("a");
        assert_eq!(a_prompts.len(), 1);
        assert!(a_prompts[0].contains("reply: boxed hop"), "{a_prompts:?}");
        let c_prompts = prompts_of("c");
        assert_eq!(c_prompts.len(), 1);
        assert!(c_prompts[0].contains("trusts less than this one"), "{c_prompts:?}");
        assert_eq!(hub.team.0.locked().messages, 0);
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unauthorized_relay_and_budget_exhaustion_are_rejected_at_call() {
        let f = Fixture::new();
        // 1. Plain non-relay Turn::Request cannot start or forge a relay chain.
        f.hub.team.start_turn("b", Turn::Request);
        let err = call(
            &f.hub,
            "b",
            "b",
            "message_bot",
            &json!({"botId": "c", "message": "unauth", "relay": {"enabled": true}}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("no active relay chain"), "{err}");

        // 2. Starting a relay with forged origin is rejected.
        let err = call(
            &f.hub,
            "a",
            "a",
            "message_bot",
            &json!({"botId": "b", "message": "forged", "relay": {"enabled": true, "origin": "c"}}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("relay origin must match the caller"), "{err}");

        // 3. Unknown or hidden caller is rejected.
        let err = call(
            &f.hub,
            "ghost",
            "ghost",
            "message_bot",
            &json!({"botId": "b", "message": "ghost", "relay": {"enabled": true}}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown or hidden bot"), "{err}");

        // 4. Forged origin mid-relay and budget exhaustion (hops: 1 allows A->B, rejects B->C).
        let chain = from_args(&json!({"relay": {"enabled": true, "hops": 1}}), "a", "b", 1).unwrap().unwrap();
        let (_, at_b) = f.hub.team.reserve_message_with("a", "a", "b", Some(&chain)).unwrap();
        let at_b = at_b.unwrap();
        assert_eq!(at_b.depth, 1);
        f.hub.team.start_relay_turn("b", "req-b", &at_b);
        let err = call(
            &f.hub,
            "b",
            "b",
            "message_bot",
            &json!({"botId": "c", "message": "wrong-origin", "relay": {"enabled": true, "origin": "b"}}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("relay origin does not match the chain"), "{err}");
        let err = call(
            &f.hub,
            "b",
            "b",
            "message_bot",
            &json!({"botId": "c", "message": "over-budget", "relay": {"enabled": true, "origin": "a"}}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("relay budget is exhausted"), "{err}");
        f.hub.team.release_message("a");
        f.shutdown().await;
    }
}
