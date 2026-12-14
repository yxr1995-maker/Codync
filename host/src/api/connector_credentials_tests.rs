use super::*;
use crate::api::dispatch;
use crate::market::{Connector, connectors, save_connectors};
use tokio::sync::mpsc::UnboundedReceiver;

/// A hub with connector `remote` waiting for sign-in, so every check fails, and bot `b` using it.
fn fixture(dir: &std::path::Path) -> (Arc<Hub>, UnboundedReceiver<Cmd>) {
    std::fs::create_dir_all(dir).unwrap();
    let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
    let bot = json!({"id":"b", "name":"B", "backend":"claude", "cwd":"/tmp", "connectors":["remote"]});
    store.save_bot(&serde_json::from_value(bot).unwrap()).unwrap();
    let hub = Hub::new(
        store,
        "test".into(),
        crate::remote::identity::Identity::load_or_create(dir).unwrap(),
        "token".into(),
        0,
    );
    let c: Connector = serde_json::from_value(json!({
        "id":"remote", "name":"Remote", "url":"https://example.com/mcp",
        "headers":{"X-Key":"first"}, "oauth":{}
    }))
    .unwrap();
    save_connectors(&hub.store, &[c]).unwrap();
    let commands = hub.attach_bot_for_test("b");
    (hub, commands)
}

fn refreshed(commands: &mut UnboundedReceiver<Cmd>) -> bool {
    let mut any = false;
    while let Ok(cmd) = commands.try_recv() {
        any |= matches!(cmd, Cmd::RefreshTools);
    }
    any
}

#[tokio::test]
async fn replacing_remote_credentials_invalidates_old_proxies_even_if_verification_fails() {
    let dir = std::env::temp_dir().join(format!("codync-credential-edit-{}", uuid::Uuid::new_v4()));
    let (hub, mut commands) = fixture(&dir);
    let before = connectors(&hub.store).unwrap().remove(0);
    let patch = json!({"id":"remote","fields":{"X-Key":"second"}});
    let error = dispatch(&hub, &Caller::Local, "credentialUpdateConnector", patch.clone()).await.unwrap_err();
    assert!(error.to_string().contains("Sign in"));
    let saved = connectors(&hub.store).unwrap().remove(0);
    assert_ne!(saved.auth_revision, before.auth_revision);
    assert_eq!(saved.headers["X-Key"], "second");
    assert!(refreshed(&mut commands), "the new revision stopped the bot's proxy: it restarts its tools");
    dispatch(&hub, &Caller::Local, "credentialUpdateConnector", patch).await.unwrap_err();
    assert_eq!(
        connectors(&hub.store).unwrap()[0].auth_revision,
        saved.auth_revision,
        "unchanged values keep the revision"
    );
    assert!(!refreshed(&mut commands), "a failed check of the same connection leaves the bot alone");
    let invalid = json!({"id":"remote","fields":{"X-Key":"third","unknown":"bad"}});
    dispatch(&hub, &Caller::Local, "credentialUpdateConnector", invalid).await.unwrap_err();
    assert_eq!(connectors(&hub.store).unwrap(), [saved], "invalid fields save neither values nor revision");
    hub.shutdown().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn remote_edits_refresh_the_bots_whenever_the_revision_moves() {
    let dir = std::env::temp_dir().join(format!("codync-remote-edit-{}", uuid::Uuid::new_v4()));
    let (hub, mut commands) = fixture(&dir);
    let rename = json!({"id":"remote","name":"Renamed"});
    dispatch(&hub, &Caller::Local, "updateConnector", rename).await.unwrap();
    assert!(!refreshed(&mut commands), "a metadata edit runs nothing new");
    let invalid = json!({"id":"remote","url":"https://example.com/other"});
    dispatch(&hub, &Caller::Local, "updateConnector", invalid).await.unwrap_err();
    assert!(!refreshed(&mut commands), "a refused edit saves nothing");
    let headers = json!({"id":"remote","headers":{"X-Key":"second"}});
    let error = dispatch(&hub, &Caller::Local, "updateConnector", headers).await.unwrap_err();
    assert!(error.to_string().contains("Sign in"), "{error}");
    assert!(refreshed(&mut commands), "the saved edit retired the bot's proxy even though its check failed");
    hub.shutdown().await;
    std::fs::remove_dir_all(dir).unwrap();
}

/// A key a server refused shows Reconnect in the list until it's replaced; the bridge's report holds no secret.
#[tokio::test]
async fn a_refused_key_needs_reconnect_until_a_new_one_is_saved() {
    let dir = std::env::temp_dir().join(format!("codync-health-{}", uuid::Uuid::new_v4()));
    let (hub, _commands) = fixture(&dir);
    market::update_connectors(&hub.store, |all| {
        all[0].oauth = None;
        all[0].auth_revision = "r1".into();
        Ok(())
    })
    .unwrap();
    let listed = || async {
        let list = dispatch(&hub, &Caller::Local, "connectors", json!({})).await.unwrap();
        list["items"][0].clone()
    };
    assert_eq!(listed().await["needsReconnect"], false);
    let report = json!({"id": "remote", "authRevision": "r1", "state": "rejected", "status": 401});
    let answer = dispatch(&hub, &Caller::Local, "connectorHealth", report).await.unwrap();
    assert_eq!((answer["changed"].clone(), answer["connector"].clone()), (json!(true), json!("custom")));
    let item = listed().await;
    assert_eq!((item["auth"].clone(), item["needsReconnect"].clone()), (json!("none"), json!(true)));
    assert_eq!(item["health"]["status"], 401);
    let phone = Caller::Device { key: "test".into(), scopes: vec![crate::store::Scope::Control] };
    assert!(crate::api::devices::permit(&phone, "connectorHealth").is_err(), "only the bridge on this computer");

    let patch = json!({"id": "remote", "fields": {"X-Key": "second"}});
    let _ = dispatch(&hub, &Caller::Local, "credentialUpdateConnector", patch).await;
    let item = listed().await;
    assert_eq!(
        (item["needsReconnect"].clone(), item["health"].clone()),
        (json!(false), Value::Null),
        "a new key clears it"
    );
    hub.shutdown().await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn connector_health_and_target_post_sanitized_chat_reconnect_notice() {
    let dir = std::env::temp_dir().join(format!("codync-chat-reconnect-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
    let bot_id = format!("b-{}", uuid::Uuid::new_v4());
    let unbound_id = format!("unbound-{}", uuid::Uuid::new_v4());
    let group_id = format!("group-{}", uuid::Uuid::new_v4());
    let remote_id = format!("rem-{}", uuid::Uuid::new_v4());
    let oauth_id = format!("oa-{}", uuid::Uuid::new_v4());
    let local_id = format!("loc-{}", uuid::Uuid::new_v4());
    let bot = json!({
        "id": bot_id, "name": "B", "backend": "claude", "cwd": "/tmp",
        "connectors": [remote_id, oauth_id, local_id]
    });
    let unbound_bot =
        json!({"id": unbound_id, "name": "Unbound", "backend": "claude", "cwd": "/tmp", "connectors": []});
    let group_bot = json!({
        "id": group_id, "name": "Group", "kind": "group", "members": [bot_id],
        "connectors": [remote_id, oauth_id, local_id]
    });
    store.save_bot(&serde_json::from_value(bot).unwrap()).unwrap();
    store.save_bot(&serde_json::from_value(unbound_bot).unwrap()).unwrap();
    store.save_bot(&serde_json::from_value(group_bot).unwrap()).unwrap();
    let hub = Hub::new(
        store,
        "test".into(),
        crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
        "token".into(),
        0,
    );
    let fixture_py = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/credential_mcp.py");
    let local_cmd = if cfg!(windows) { "python" } else { "python3" };
    let connectors_list: Vec<Connector> = serde_json::from_value(json!([
        {"id": remote_id, "name": "PostHog", "url": "https://mcp.example.com/mcp?secret=q", "headers": {"Authorization": "Bearer sec"}, "authRevision": "r1"},
        {"id": oauth_id, "name": "Linear", "url": "https://mcp.linear.app/mcp", "oauth": {}, "authRevision": "r1"},
        {"id": local_id, "name": "LocalTool", "command": local_cmd, "args": [fixture_py], "env": {"API_KEY": "bad"}, "authRevision": "r1"}
    ]))
    .unwrap();
    save_connectors(&hub.store, &connectors_list).unwrap();

    // 1. Stale epoch is ignored and posts no notice.
    let stale_epoch = market::health::epoch(&hub.store, &remote_id);
    market::health::clear(&hub.store, &remote_id);
    dispatch(
        &hub,
        &Caller::Local,
        "connectorHealth",
        json!({"id": remote_id, "authRevision": "r1", "epoch": stale_epoch, "state": "rejected", "status": 401, "botId": bot_id}),
    )
    .await
    .unwrap();
    assert!(hub.store.history(&bot_id, i64::MAX, 50).unwrap().is_empty());

    // 2. Current epoch posts one sanitized notice and deduplicates repeated calls.
    let now_epoch = market::health::epoch(&hub.store, &remote_id);
    for _ in 0..2 {
        dispatch(
            &hub,
            &Caller::Local,
            "connectorHealth",
            json!({"id": remote_id, "authRevision": "r1", "epoch": now_epoch, "state": "rejected", "status": 401, "botId": bot_id}),
        )
        .await
        .unwrap();
    }
    let reconnect_notices = |target_id: &str| {
        hub.store
            .history(&bot_id, i64::MAX, 50)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "notice" && e.data["connectorReconnect"]["connectorId"] == target_id)
            .collect::<Vec<_>>()
    };
    let rem_notices = reconnect_notices(&remote_id);
    assert_eq!(rem_notices.len(), 1);
    assert_eq!(rem_notices[0].data["connectorReconnect"]["status"], 401);
    assert!(!rem_notices[0].data.to_string().contains("sec"));

    // 2.5 Unbound bot and group IDs never receive reconnect notices even if passed as botId.
    let now_epoch = market::health::epoch(&hub.store, &remote_id);
    for forbidden in [&unbound_id, &group_id] {
        dispatch(
            &hub,
            &Caller::Local,
            "connectorHealth",
            json!({"id": remote_id, "authRevision": "r1", "epoch": now_epoch, "state": "rejected", "status": 401, "botId": forbidden}),
        )
        .await
        .unwrap();
        assert!(
            dispatch(
                &hub,
                &Caller::Local,
                "connectorTarget",
                json!({"id": oauth_id, "stale": false, "botId": forbidden})
            )
            .await
            .is_err()
        );
        assert!(hub.store.history(forbidden, i64::MAX, 50).unwrap().is_empty(), "expected no notice for {forbidden}");
    }

    // 3. connectorTarget with botId on a signed-out OAuth connector notifies chat as well.
    assert!(
        dispatch(&hub, &Caller::Local, "connectorTarget", json!({"id": oauth_id, "stale": false, "botId": bot_id}))
            .await
            .is_err()
    );
    let oa_notices = reconnect_notices(&oauth_id);
    assert_eq!(oa_notices.len(), 1);
    assert_eq!(oa_notices[0].data["connectorReconnect"]["name"], "Linear");

    // 4. Local stdio connector rejected state clears when credentialUpdateConnector saves new env keys.
    dispatch(
        &hub,
        &Caller::Local,
        "connectorHealth",
        json!({"id": local_id, "authRevision": "r1", "state": "rejected", "status": 401, "botId": bot_id}),
    )
    .await
    .unwrap();
    assert_eq!(reconnect_notices(&local_id).len(), 1);
    dispatch(
        &hub,
        &Caller::Local,
        "credentialUpdateConnector",
        json!({"id": local_id, "fields": {"API_KEY": "test-private-key"}}),
    )
    .await
    .unwrap();
    let list = dispatch(&hub, &Caller::Local, "connectors", json!({})).await.unwrap();
    let local_item = list["items"].as_array().unwrap().iter().find(|i| i["id"] == local_id).unwrap();
    assert_eq!((local_item["needsReconnect"].clone(), local_item["health"].clone()), (json!(false), Value::Null));

    hub.shutdown().await;
    std::fs::remove_dir_all(dir).unwrap();
}
