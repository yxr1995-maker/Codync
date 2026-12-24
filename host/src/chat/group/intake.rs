//! Recovery for a group @ turn that failed before its member could answer.
//!
//! A failed intake used to post a passive error line and then wait out the room's whole member timeout: no retry,
//! no wake for the room's admin. This module gives the failure a durable per-trigger claim, a bounded number of
//! retries while a retry can still help, and a fail-closed escalation that wakes the admin's own room turn once.
//!
//! All state lives in the host store's KV: a host restart keeps the claim, so a restart cannot re-open an intake that
//! already exhausted its retries or duplicated an escalation.

use crate::LockExt;
use crate::hub::Hub;
use crate::store::Lane;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

/// Bounded: a failure that repeats is not allowed to occupy the room indefinitely.
const MAX_RETRIES: u32 = 2;

/// Serializes KV claim updates inside one host. The KV itself survives restarts; this mutex only closes the
/// read-modify-write race between two failures arriving in the same tick.
static CLAIM_LOCK: Mutex<()> = Mutex::new(());

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Claim {
    retries: u32,
    escalated: bool,
}

/// `group_id`/`member`/`trigger` identify one user @ turn. Keeping the trigger in the key means a later, different
/// user message gets its own budget and is never suppressed by an earlier failure's claim.
fn key(group_id: &str, member: &str, trigger: i64) -> String {
    format!("group.intake.recovery:{group_id}:{member}:{trigger}")
}

fn load(hub: &Hub, key: &str) -> Claim {
    hub.store.kv_get(key).and_then(|raw| serde_json::from_str::<Claim>(&raw).ok()).unwrap_or_default()
}

fn save(hub: &Hub, key: &str, claim: &Claim) -> Result<()> {
    hub.store.kv_set(key, &serde_json::to_string(claim)?)
}

/// The most recent user message's seq: a stable identity for the @ turn being recovered.
fn trigger(hub: &Hub, lane: &Lane) -> i64 {
    hub.store
        .messages_after(lane, 0, i64::MAX)
        .ok()
        .and_then(|entries| entries.iter().rev().find(|entry| entry.kind != "notice").map(|entry| entry.seq))
        .unwrap_or(0)
}

/// A failure is retryable only when no exhausted/cooling condition is named. When every profile or fallback is
/// spent the next attempt cannot help: escalate at once instead of delaying the user.
fn retryable(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    !["exhausted", "all profiles", "all fallbacks", "cooling", "cooldown", "no usable profile", "no healthy"]
        .iter()
        .any(|marker| lower.contains(marker))
}

/// A member's @ turn failed before it answered. Retry a bounded number of times, then wake the room's admin.
/// Returns what happened, for tests and for the caller's log.
pub(crate) fn failed(hub: &Hub, group_id: &str, lane: &Lane, member: &str, error: &anyhow::Error) -> &'static str {
    let reason = format!("{error:#}");
    let meta = crate::chat::group::stored_meta(hub, group_id);
    let _guard = CLAIM_LOCK.locked();
    let claim_key = key(group_id, member, trigger(hub, lane));
    let mut claim = load(hub, &claim_key);

    if !claim.escalated && claim.retries < MAX_RETRIES && retryable(&reason) {
        claim.retries += 1;
        if save(hub, &claim_key, &claim).is_ok() {
            super::speak::retry_member(hub, group_id, member, &reason, claim.retries);
            return "retry";
        }
    }

    if !claim.escalated {
        claim.escalated = true;
        if save(hub, &claim_key, &claim).is_ok() {
            let admin = if meta.admin_id == member { group_id.to_owned() } else { meta.admin_id.clone() };
            super::speak::escalate_admin(hub, group_id, &admin, member, &reason, cooldown_state(&reason));
            return "escalated";
        }
    }
    "deduplicated"
}

/// What the escalation's admin turn is told about the failure's profiles/cooldown state.
fn cooldown_state(reason: &str) -> &str {
    if retryable(reason) {
        "no profile was reported cooling; retry budget exhausted"
    } else {
        "a profile/fallback is exhausted or cooling: do not retry it"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;
    use crate::store::{BotConfig, Store};
    use serde_json::json;
    use std::path::Path;
    use std::sync::Arc;

    fn test_group() -> (Arc<Hub>, Lane) {
        let dir = std::env::temp_dir().join(format!("codync-intake-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        for (id, kind) in [("admin", "group"), ("worker", "bot"), ("worker2", "bot")] {
            let mut value = json!({
                "id": id, "name": id, "backend": "fixture", "command": "true", "cwd": dir, "notify": false
            });
            if kind == "group" {
                value["members"] = json!(["admin", "worker", "worker2"]);
            }
            let cfg: BotConfig = serde_json::from_value(value).unwrap();
            store.save_bot(&cfg).unwrap();
        }
        store.kv_set("group_meta:g1", &json!({"revision": 1, "adminId": "admin"}).to_string()).unwrap();
        let hub = Hub::new(store, "test".into(), Identity::load_or_create(&dir).unwrap(), "test".into(), 0);
        let lane = Lane::main("g1");
        hub.add_entry(&lane, crate::store::EntryKind::User, 1, &json!({"text": "@worker do it"}));
        hub.groups.hold_for_test(&lane);
        (hub, lane)
    }

    #[test]
    fn only_transient_failures_are_retried() {
        assert!(retryable("the actor stopped"));
        assert!(!retryable("all profiles and fallbacks exhausted"));
        assert!(!retryable("profile is cooling until later"));
    }

    #[test]
    fn transient_failure_retries_bounded_then_wakes_admin_once() {
        let (hub, lane) = test_group();
        let err = anyhow::anyhow!("the actor stopped");
        assert_eq!(failed(&hub, "g1", &lane, "worker", &err), "retry");
        assert_eq!(hub.groups.queued_members_for_test("g1"), vec!["worker"]);
        assert_eq!(failed(&hub, "g1", &lane, "worker", &err), "retry");
        assert_eq!(hub.groups.queued_members_for_test("g1"), vec!["worker", "worker"]);
        assert_eq!(failed(&hub, "g1", &lane, "worker", &err), "escalated");
        assert_eq!(hub.groups.queued_members_for_test("g1"), vec!["worker", "worker", "admin"]);
        // A repeated tick does not wake the admin twice.
        assert_eq!(failed(&hub, "g1", &lane, "worker", &err), "deduplicated");
        assert_eq!(hub.groups.queued_members_for_test("g1").len(), 3);
        let claim = load(&hub, &key("g1", "worker", trigger(&hub, &lane)));
        assert_eq!(claim.retries, MAX_RETRIES);
        assert!(claim.escalated);
    }

    #[test]
    fn exhausted_profiles_escalate_immediately_without_retry() {
        let (hub, lane) = test_group();
        let err = anyhow::anyhow!("all profiles and fallbacks exhausted");
        assert_eq!(failed(&hub, "g1", &lane, "worker2", &err), "escalated");
        assert_eq!(hub.groups.queued_members_for_test("g1"), vec!["admin"]);
        assert_eq!(failed(&hub, "g1", &lane, "worker2", &err), "deduplicated");
        assert_eq!(hub.groups.queued_members_for_test("g1").len(), 1);
    }

    #[test]
    fn a_restart_keeps_the_claim() {
        let raw = serde_json::to_string(&Claim { retries: 2, escalated: true }).unwrap();
        let parsed: Claim = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.retries, 2);
        assert!(parsed.escalated);
    }
}
