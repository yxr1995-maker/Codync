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

    fn remote_row() -> Record {
        Record {
            id: uuid::Uuid::new_v4().simple().to_string(),
            back: Back::Remote {
                network: "network".into(),
                computer: "computer".into(),
                sender: "sender".into(),
                recipient: endpoint("c"),
            },
            target: Target::Local { bot: "c".into() },
            brief: "self-contained remote task".into(),
            phase: Phase::Queued,
            result: None,
            created_at: now_ms(),
            delivered: false,
        }
    }
}

#[tokio::test]
async fn api_refusals_are_recorded_once_at_the_boundary_that_denies() {
    let f = Fixture::new();
    f.hub.analytics.set_enabled(&f.hub.store, true).unwrap();
    let thread: BotConfig = serde_json::from_value(json!({
        "id": "thread-task", "threadOf": "b", "name": "b", "backend": "fixture", "cwd": f.dir
    }))
    .unwrap();
    f.hub.store.save_bot(&thread).unwrap();
    f.hub
        .store
        .kv_set(
            "work.b",
            &json!([{
                "id": "task", "title": "Work", "brief": "x", "status": "working", "order": 0,
                "createdAt": 0, "thread": thread.id, "chat": {"group": {"id": "delegation-room", "name": "Room"}},
                "address": {"scope": "group", "bot": "b", "group": "delegation-room"}
            }])
            .to_string(),
        )
        .unwrap();
    for actor in [Fixture::turn("b"), thread.id.clone()] {
        let error = crate::api::dispatch(
            &f.hub,
            &crate::api::devices::Caller::Local,
            "teamCall",
            json!({
                "botId": actor, "name": "message_bot", "arguments": {"botId": "c", "message": "task"}
            }),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("only this group's valid administrator"), "{error}");
    }
    f.admin("b");
    // Both checks succeed. The later bad-arguments refusal must not become an authority event.
    let error = crate::api::dispatch(
        &f.hub,
        &crate::api::devices::Caller::Local,
        "teamCall",
        json!({
            "botId": Fixture::turn("b"), "name": "message_bot",
            "arguments": {"botId": "c", "message": "task", "replyTo": "private-request"}
        }),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("not a private reply"), "{error}");
    let events = analytics::tests::drained(&f.hub);
    let refusals: Vec<_> = events.iter().filter(|event| event["event"] == "group_delegation").collect();
    assert_eq!(refusals.len(), 2, "one event for each denied API attempt: {events:?}");
    for event in refusals {
        assert_eq!(event["properties"]["outcome"], "refused");
        assert_eq!(event["properties"]["route"], "none");
        assert_eq!(event["properties"]["reason"], "authority");
        assert!(event["properties"].get("botId").is_none());
        assert!(event["properties"].get("message").is_none());
    }
    assert!(f.hub.team.open_for("c").is_empty());
    assert_eq!(f.hub.store.kv_prefix(PREFIX), Vec::<String>::new());
}

#[tokio::test]
async fn a_removed_lead_admin_or_actor_cannot_delegate() {
    let f = Fixture::new();
    f.admin("a");
    let mut group = f.hub.store.bot("delegation-room").unwrap().unwrap().config;
    group.members.retain(|member| member != "a");
    f.hub.store.save_bot(&group).unwrap();
    assert!(authorize(&f.hub, &Fixture::turn("a"), "a").unwrap_err().to_string().contains("no longer a member"));
    group.members.push("a".into());
    f.hub.store.save_bot(&group).unwrap();
    f.hub.store.delete_bot(&Fixture::turn("a")).unwrap();
    assert!(is_group_turn(&f.hub, &Fixture::turn("a")));
    assert!(authorize(&f.hub, &Fixture::turn("a"), "a").unwrap_err().to_string().contains("actor was deleted"));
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

#[test]
fn duplicate_remote_request_is_idempotent_and_changed_body_is_rejected() {
    let f = Fixture::new();
    let row = Fixture::remote_row();
    assert_eq!(transport::save_request(&f.hub, &row).unwrap(), transport::RequestDisposition::Start);
    assert_eq!(load(&f.hub, &row.id).unwrap().unwrap(), row);

    let mut duplicate = row.clone();
    duplicate.created_at += 1;
    duplicate.phase = Phase::Completed;
    duplicate.result = Some("other result".into());
    assert_eq!(transport::save_request(&f.hub, &duplicate).unwrap(), transport::RequestDisposition::Duplicate);
    assert_eq!(load(&f.hub, &row.id).unwrap().unwrap(), row);

    let mut changed = row.clone();
    changed.brief = "changed task".into();
    assert_eq!(
        transport::save_request(&f.hub, &changed).unwrap_err().to_string(),
        "group task body changed after it was saved"
    );
    assert_eq!(load(&f.hub, &row.id).unwrap().unwrap(), row);

    let mut empty = row.clone();
    empty.brief.clear();
    let error = transport::save_request(&f.hub, &empty).unwrap_err().to_string();
    assert!(error.contains("message must be nonempty"), "{error}");
    let mut oversized = row.clone();
    oversized.brief = "x".repeat(super::super::MAX_MESSAGE_BYTES + 1);
    let error = transport::save_request(&f.hub, &oversized).unwrap_err().to_string();
    assert!(error.contains("message must be nonempty"), "{error}");

    let mut rebound = row.clone();
    rebound.target = Target::Local { bot: "a".into() };
    assert_eq!(transport::save_request(&f.hub, &rebound).unwrap_err().to_string(), "request identity is already bound");
    assert_eq!(load(&f.hub, &row.id).unwrap().unwrap(), row);
}

#[test]
fn duplicate_remote_terminal_result_preserves_result_and_does_not_duplicate_notice() {
    let f = Fixture::new();
    let mut row = f.row();
    row.target = Target::Remote {
        network: "network".into(),
        computer: "computer".into(),
        agent: "recipient".into(),
        sender: "sender".into(),
    };
    assert!(save_new(&f.hub, &row).unwrap());
    assert!(finish(&f.hub, &row.id, Phase::Completed, "canonical result").unwrap());
    let notices_before = f.hub.store.history("delegation-room", i64::MAX, 100).unwrap();
    assert_eq!(notices_before.len(), 1);

    transport::receive_result(&f.hub, &row.id, Phase::Completed, "late duplicate body").unwrap();
    let saved = load(&f.hub, &row.id).unwrap().unwrap();
    assert_eq!(saved.phase, Phase::Completed);
    assert_eq!(saved.result.as_deref(), Some("canonical result"));
    assert!(saved.delivered);
    for invalid in [String::new(), "x".repeat(super::super::MAX_MESSAGE_BYTES + 1)] {
        assert!(transport::receive_result(&f.hub, &row.id, Phase::Failed, &invalid).is_err());
        assert_eq!(load(&f.hub, &row.id).unwrap().unwrap(), saved);
    }
    transport::receive_result(&f.hub, &row.id, Phase::Completed, "another duplicate").unwrap();
    transport::receive_result(&f.hub, &row.id, Phase::Failed, "conflicting terminal result").unwrap();
    assert_eq!(load(&f.hub, &row.id).unwrap().unwrap(), saved);
    assert_eq!(f.hub.store.history("delegation-room", i64::MAX, 100).unwrap().len(), 1);
}

#[tokio::test]
async fn cancel_ignores_brief_and_tombstone_blocks_a_later_request() {
    let f = Fixture::new();
    let row = Fixture::remote_row();
    assert_eq!(transport::save_request(&f.hub, &row).unwrap(), transport::RequestDisposition::Start);
    transport::receive_cancel(&f.hub, &row.id, &row.back, "c").unwrap();
    let cancelled = load(&f.hub, &row.id).unwrap().unwrap();
    assert_eq!(cancelled.phase, Phase::Cancelled);
    assert_eq!(cancelled.brief, row.brief);
    assert_eq!(transport::save_request(&f.hub, &row).unwrap(), transport::RequestDisposition::Duplicate);
    assert_eq!(load(&f.hub, &row.id).unwrap().unwrap(), cancelled);

    let delayed = Fixture::remote_row();
    transport::receive_cancel(&f.hub, &delayed.id, &delayed.back, "c").unwrap();
    let tombstone = load(&f.hub, &delayed.id).unwrap().unwrap();
    assert_eq!(tombstone.phase, Phase::Cancelled);
    assert_eq!(tombstone.brief, "");
    assert_eq!(
        transport::save_request(&f.hub, &delayed).unwrap_err().to_string(),
        "group task body changed after it was saved"
    );
    assert_eq!(load(&f.hub, &delayed.id).unwrap().unwrap(), tombstone);
    transport::receive_cancel(&f.hub, &delayed.id, &delayed.back, "c").unwrap();
    assert_eq!(load(&f.hub, &delayed.id).unwrap().unwrap(), tombstone);
}
