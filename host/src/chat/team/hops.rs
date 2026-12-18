//! How many steps bots may take in a row without the user: one setting for messages between bots and for work a
//! bot's turn adds, on this computer and in the chains codync-network carries.
//!
//! A chain stopped at the limit leaves the user the Continue notice ([`super::limit`]), which starts a fresh chain.
//! The limit is the `team_max_hops` kv entry; a missing or unreadable value is [`DEFAULT_MAX_HOPS`], and a value
//! outside [`MIN_MAX_HOPS`]..=[`MAX_MAX_HOPS`] is clamped into it (a host from before the setting, or a hand-edited
//! store, must never lock bots out entirely or let a chain run away).

use crate::store::Store;
use anyhow::{Result, ensure};

/// The limit a computer uses until the user picks one.
pub const DEFAULT_MAX_HOPS: u8 = codync_network::guard::DEFAULT_MAX_HOPS;
/// The smallest the user may pick.
pub const MIN_MAX_HOPS: u8 = codync_network::guard::MIN_MAX_HOPS;
/// The largest the user may pick.
pub const MAX_MAX_HOPS: u8 = codync_network::guard::MAX_MAX_HOPS;
/// The kv key of the limit.
pub const KV: &str = "team_max_hops";

/// The handoff limit: the `team_max_hops` setting, clamped to the range, or the default when unset or unreadable.
pub fn limit(store: &Store) -> u8 {
    store.kv_get(KV).as_deref().map_or(DEFAULT_MAX_HOPS, |raw| match raw.trim().parse::<u32>() {
        Ok(value) => clamp(value),
        Err(_) => DEFAULT_MAX_HOPS,
    })
}

/// The user's choice: within the range, saved, and returned for the running host to use.
pub fn set(store: &Store, value: u32) -> Result<u8> {
    ensure!(
        (u32::from(MIN_MAX_HOPS)..=u32::from(MAX_MAX_HOPS)).contains(&value),
        "the handoff limit must be {MIN_MAX_HOPS} to {MAX_MAX_HOPS}"
    );
    store.kv_set(KV, &value.to_string())?;
    // In range, so it is a `u8`: the limit itself lives in the range, clamped on read.
    Ok(clamp(value))
}

fn clamp(value: u32) -> u8 {
    u8::try_from(value.clamp(u32::from(MIN_MAX_HOPS), u32::from(MAX_MAX_HOPS)))
        .expect("the clamped handoff limit is a u8")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn store() -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("codync-hops-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        (Store::open(&dir.join("test.db")).unwrap(), dir)
    }

    #[test]
    fn unset_reads_as_fifty() {
        let (store, dir) = store();
        assert_eq!(limit(&store), DEFAULT_MAX_HOPS);
        assert_eq!(DEFAULT_MAX_HOPS, 50);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn both_ends_of_the_range_are_kept() {
        let (store, dir) = store();
        for value in [1, 100] {
            store.kv_set(KV, &value.to_string()).unwrap();
            assert_eq!(limit(&store), value);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let (store, dir) = store();
        store.kv_set(KV, "0").unwrap();
        assert_eq!(limit(&store), MIN_MAX_HOPS);
        store.kv_set(KV, "200").unwrap();
        assert_eq!(limit(&store), MAX_MAX_HOPS);
        // A value that isn't a number at all can't name a limit: the default stands.
        store.kv_set(KV, "many").unwrap();
        assert_eq!(limit(&store), DEFAULT_MAX_HOPS);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_setter_refuses_values_outside_the_range_and_saves_the_rest() {
        let (store, dir) = store();
        for bad in [0, 101] {
            assert!(set(&store, bad).is_err(), "{bad} must be refused");
            assert_eq!(limit(&store), DEFAULT_MAX_HOPS, "a refused value is not saved");
        }
        assert_eq!(set(&store, 1).unwrap(), 1);
        assert_eq!(limit(&store), 1);
        assert_eq!(set(&store, 100).unwrap(), 100);
        assert_eq!(limit(&store), 100);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cross_machine_message_enforces_max_hops_exact_and_plus_one_boundary() {
        use crate::chat::calls::context::tests::bot;
        use crate::chat::team::{Turn, remote};
        use crate::hub::Hub;
        use crate::remote::identity::Identity;
        use codync_network::{Agent, AgentKind, Connector, Node, Reach};
        use serde_json::json;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("codync-hops-boundary-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let store = Store::open(&dir.join("codync.db")).expect("open store");
        let mika = bot("mika", "Mika", "/tmp");
        store.save_bot(&mika).expect("save mika");
        let hub = Hub::new(store, "desk".into(), Identity::load_or_create(&dir).expect("identity"), "tok".into(), 0);

        let (desk, _desk_inbox) = Node::start(&dir.join("desk-net"), &Connector::Private).await.expect("start desk");
        desk.create("desk").expect("create desk network");
        let (laptop, mut laptop_inbox) =
            Node::start(&dir.join("laptop-net"), &Connector::Private).await.expect("start laptop");
        let reviewer =
            Agent { id: "reviewer".into(), name: "Reviewer".into(), about: String::new(), kind: AgentKind::Codync };
        laptop.set_agents([(reviewer, Reach::App)]);
        laptop.join(&desk.invite().expect("invite"), "laptop").await.expect("join laptop");

        let desk_slot = crate::network::attach_test_node(&hub, "home", "home", desk);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let peers = desk_slot.node.peers().await.unwrap_or_default();
                if peers.iter().any(|p| p.name == "laptop" && p.agents.iter().any(|a| a.id == "reviewer")) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("laptop agent listed on desk");

        let to = match hub.network.recipient("reviewer@laptop").expect("resolve recipient") {
            crate::network::Recipient::There(t) => t,
            crate::network::Recipient::Here(_) => panic!("expected remote recipient"),
        };

        // Configure max_hops = 3 on both sender and receiver.
        let limit = set(&hub.store, 3).expect("persist max_hops=3");
        hub.network.set_max_hops(&hub.team, limit);
        laptop.set_max_hops(limit);

        // hops == max_hops (Turn::Chat(2) -> outgoing hop 3) is admitted and delivered.
        hub.team.start_turn(&mika.id, Turn::Chat(2));
        let ok = remote::message(&hub, &mika, &mika.id, &to, "at exact hop boundary")
            .await
            .expect("hops == max_hops should succeed");
        assert_eq!(ok["status"], json!("queued"));
        let delivered = tokio::time::timeout(Duration::from_secs(5), laptop_inbox.recv())
            .await
            .expect("laptop receives boundary message")
            .expect("inbox open");
        assert_eq!(delivered.hops, 3);
        hub.team.end_turn(&mika.id);

        // hops == max_hops + 1 (Turn::Chat(3) -> outgoing hop 4) is refused on sender pre-check.
        hub.team.start_turn(&mika.id, Turn::Chat(3));
        let sender_err = remote::message(&hub, &mika, &mika.id, &to, "past sender limit")
            .await
            .expect_err("hops == max_hops + 1 must be refused")
            .to_string();
        assert!(sender_err.contains("3 handoffs"), "unexpected refusal: {sender_err}");
        assert!(laptop_inbox.try_recv().is_err(), "refused boundary message must not be delivered");

        // Raise sender to 10 while receiver stays at 3: receiver guard still refuses hop 4.
        let higher = set(&hub.store, 10).expect("persist max_hops=10");
        hub.network.set_max_hops(&hub.team, higher);
        let recv_err = remote::message(&hub, &mika, &mika.id, &to, "past receiver limit")
            .await
            .expect_err("receiver guard must refuse hops == max_hops + 1")
            .to_string();
        assert!(recv_err.contains("3 handoffs"), "expected receiver refusal naming 3 handoffs, got: {recv_err}");
        assert!(laptop_inbox.try_recv().is_err(), "receiver must drop refused message");
        hub.team.end_turn(&mika.id);

        desk_slot.node.shutdown().await;
        laptop.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn take_in_concurrent_with_set_team_max_hops_never_leaves_stale_limit() {
        use crate::api::devices::Caller;
        use crate::hub::Hub;
        use crate::network::saved::Saved;
        use crate::remote::identity::Identity;
        use codync_network::{Connector, Node};
        use serde_json::json;
        use std::sync::{Arc, Barrier};

        let dir = std::env::temp_dir().join(format!("codync-hops-race-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let store = Store::open(&dir.join("codync.db")).expect("open store");
        let hub = Hub::new(store, "race".into(), Identity::load_or_create(&dir).expect("identity"), "tok".into(), 0);

        let mut prepared = Vec::new();
        for idx in 0..6 {
            let (node, inbox) =
                Node::start(&dir.join(format!("n{idx}")), &Connector::Private).await.expect("start node");
            let saved = Saved::new(format!("net-{idx}"), format!("net-{idx}"), Connector::Private);
            prepared.push((saved, node, inbox));
        }

        let barrier = Arc::new(Barrier::new(prepared.len() + 1));
        let mut handles = Vec::with_capacity(prepared.len());
        for (saved, node, inbox) in prepared {
            let hub = Arc::clone(&hub);
            let barrier = Arc::clone(&barrier);
            handles.push(tokio::task::spawn_blocking(move || {
                barrier.wait();
                crate::network::take_in(&hub, &saved, node, inbox);
            }));
        }

        let setter_hub = Arc::clone(&hub);
        let setter_barrier = Arc::clone(&barrier);
        let setter = tokio::spawn(async move {
            setter_barrier.wait();
            for next in [12_u64, 23, 34, 45, 7] {
                let res = crate::api::dispatch(&setter_hub, &Caller::Local, "setTeamMaxHops", json!({"limit": next}))
                    .await
                    .expect("setTeamMaxHops succeeds");
                assert_eq!(res["limit"], json!(next));
                tokio::task::yield_now().await;
            }
        });

        setter.await.expect("setter joins");
        for handle in handles {
            handle.await.expect("take_in joins");
        }

        let slots = hub.network.slots();
        assert_eq!(slots.len(), 6, "all 6 slots registered");
        assert_eq!(hub.team.max_hops(), 7, "team limit settled on final value");
        for slot in &slots {
            assert_eq!(slot.node.max_hops(), 7, "slot {} missed final max_hops=7", slot.id);
        }

        for slot in slots {
            slot.node.shutdown().await;
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
