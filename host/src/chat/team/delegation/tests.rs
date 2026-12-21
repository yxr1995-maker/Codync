//! These tests never start a host, listener or agent. Every store and identity is disposable.
use super::*;
use crate::store::Store;
use std::path::PathBuf;

struct Fixture {
    hub: Arc<Hub>,
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("codync-delegation-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();
        store.kv_set("analytics_enabled", "false").unwrap();
        for (id, lead) in [("a", true), ("b", false), ("c", false)] {
            let cfg: BotConfig = serde_json::from_value(json!({
                "id": id, "name": id, "backend": "fixture", "cwd": dir, "lead": lead
            }))
            .unwrap();
            store.save_bot(&cfg).unwrap();
        }
        let group: BotConfig = serde_json::from_value(json!({
            "id": "delegation-room", "kind": "group", "name": "Room", "members": ["a", "b"]
        }))
        .unwrap();
        store.save_bot(&group).unwrap();
        for member in ["a", "b"] {
            let actor: BotConfig = serde_json::from_value(json!({
                "id": chats::id(&group.id, member), "threadOf": member,
                "name": member, "backend": "fixture", "cwd": dir
            }))
            .unwrap();
            store.save_bot(&actor).unwrap();
        }
        let hub = Hub::with_plugins_root(
            store,
            "delegation-test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
            "disposable-token".into(),
            19333,
            dir.join("plugins"),
        );
        for member in ["a", "b"] {
            hub.set_runtime(&chats::id(&group.id, member), |runtime| {
                runtime.lane = Some(Lane::main(&group.id));
            });
        }
        Self { hub, dir }
    }

    fn turn(member: &str) -> String {
        chats::id("delegation-room", member)
    }

    fn admin(&self, member: &str) {
        self.hub.store.kv_set("group_meta:delegation-room", &json!({"adminId": member}).to_string()).unwrap();
    }

    fn row(&self) -> Record {
        Record {
            id: uuid::Uuid::new_v4().simple().to_string(),
            back: Back::Group {
                address: ReturnAddress {
                    group: "delegation-room".into(),
                    member: "a".into(),
                    membership_rev: self.hub.store.group_membership_rev("delegation-room").unwrap().unwrap(),
                },
            },
            target: Target::Local { bot: "c".into() },
            brief: "self-contained task".into(),
            phase: Phase::Queued,
            result: None,
            created_at: now_ms(),
            delivered: false,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).unwrap();
    }
}

#[tokio::test]
async fn lead_without_admin_and_selected_admin_are_authorized() {
    let f = Fixture::new();
    assert!(authorize(&f.hub, &Fixture::turn("a"), "a").is_ok());
    assert!(authorize(&f.hub, &Fixture::turn("b"), "b").is_err());
    f.admin("b");
    assert!(authorize(&f.hub, &Fixture::turn("b"), "b").is_ok());
    assert!(authorize(&f.hub, &Fixture::turn("a"), "a").is_err());
}

#[tokio::test]
async fn unreadable_admin_metadata_does_not_enable_lead_fallback() {
    let f = Fixture::new();
    f.hub.store.kv_set("group_meta:delegation-room", "{invalid").unwrap();
    assert!(authorize(&f.hub, &Fixture::turn("a"), "a").is_err());
}

#[tokio::test]
async fn actor_owner_and_live_membership_are_required() {
    let f = Fixture::new();
    assert!(authorize(&f.hub, &Fixture::turn("a"), "b").is_err());
    assert!(authorize(&f.hub, "a", "a").is_err());
    let mut group = f.hub.store.bot("delegation-room").unwrap().unwrap().config;
    group.members.retain(|member| member != "a");
    f.hub.store.save_bot(&group).unwrap();
    assert!(authorize(&f.hub, &Fixture::turn("a"), "a").is_err());
}

#[tokio::test]
async fn private_and_other_group_cancellation_do_not_change_the_ledger() {
    let f = Fixture::new();
    let row = f.row();
    assert!(save_new(&f.hub, &row).unwrap());
    assert!(cancel(&f.hub, "a", "a", &row.id).await.is_err());
    assert!(cancel(&f.hub, "b", &Fixture::turn("b"), &row.id).await.is_err());
    assert!(cancel(&f.hub, "a", &chats::id("another-room", "a"), &row.id).await.is_err());
    assert_eq!(load(&f.hub, &row.id).unwrap().unwrap().phase, Phase::Queued);
    for chat in ["a", "b", "c", "delegation-room"] {
        assert!(f.hub.store.history(chat, i64::MAX, 100).unwrap().is_empty());
    }
}

#[tokio::test]
async fn reading_or_editing_workspace_preserves_return_but_leave_rejoin_invalidates_it() {
    let f = Fixture::new();
    let row = f.row();
    let Back::Group { address } = &row.back else { unreachable!() };
    f.hub.store.mark_read("delegation-room").unwrap();
    assert!(live_return(&f.hub, address).unwrap());
    let mut group = f.hub.store.bot("delegation-room").unwrap().unwrap().config;
    group.cwd = f.dir.to_string_lossy().into_owned();
    f.hub.store.save_bot(&group).unwrap();
    assert!(live_return(&f.hub, address).unwrap());
    group.members.retain(|member| member != "a");
    f.hub.store.save_bots(&[group.clone()]).unwrap();
    group.members.push("a".into());
    f.hub.store.save_bot(&group).unwrap();
    assert!(!live_return(&f.hub, address).unwrap());
    publish(&f.hub, &row).unwrap();
    assert!(f.hub.store.history("delegation-room", i64::MAX, 100).unwrap().is_empty());
}

#[tokio::test]
async fn results_are_public_idempotent_not_private_mail() {
    let f = Fixture::new();
    let row = f.row();
    assert!(save_new(&f.hub, &row).unwrap());
    finish(&f.hub, &row.id, Phase::Completed, "task result").unwrap();
    let completed = load(&f.hub, &row.id).unwrap().unwrap();
    publish(&f.hub, &completed).unwrap();
    publish(&f.hub, &completed).unwrap();
    let entries = f.hub.store.history("delegation-room", i64::MAX, 100).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, "notice");
    assert_eq!(entries[0].data["groupDelegation"]["status"], "completed");
    for chat in ["a", "b", "c"] {
        assert!(f.hub.store.history(chat, i64::MAX, 100).unwrap().is_empty());
        assert!(super::super::conversation::take_news(&f.hub.store, chat).is_none());
    }
    assert!(f.hub.store.bots().unwrap().iter().all(|row| row.config.conversation.is_none()));
}
