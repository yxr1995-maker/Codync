use crate::LockExt;
use crate::agent::login_profiles;
use crate::api::devices::Caller;
use crate::api::{dispatch, error_status};
use crate::hub::Hub;
use crate::remote::identity::Identity;
use crate::store::{Scope, Store};
use axum::http::StatusCode;
use serde_json::json;
use std::sync::Arc;

fn test_hub() -> (Arc<Hub>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("codync-api-profile-sync-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let store = Store::open(&dir.join("host.db")).expect("store");
    *store.secret_key.locked() = Some(zeroize::Zeroizing::new(vec![5; 32]));
    let hub = Hub::new(store, "api-sync-test".into(), Identity::load_or_create(&dir).expect("id"), "tok".into(), 0);
    hub.profile_sync.set_slots_dir_for_test(dir.join("login-profiles"));
    (hub, dir)
}

#[tokio::test]
async fn api_methods_enforce_caller_permissions_and_input_validation() {
    let (hub, dir) = test_hub();
    let control = Caller::Device { key: "dev1".into(), scopes: vec![Scope::Control] };
    let screen = Caller::Device { key: "dev2".into(), scopes: vec![Scope::Screen] };
    let pairing = Caller::Pairing { key: "pair1".into() };

    for method in
        ["loginProfileSyncStatus", "syncLoginProfilesEnv", "pushOAuthLoginProfile", "setOAuthLoginProfileOwnership"]
    {
        let err_screen = dispatch(&hub, &screen, method, json!({})).await.expect_err("screen denied");
        assert_eq!(error_status(&err_screen).0, StatusCode::FORBIDDEN);
        let err_pair = dispatch(&hub, &pairing, method, json!({})).await.expect_err("pairing denied");
        assert_eq!(error_status(&err_pair).0, StatusCode::FORBIDDEN);
    }

    // Local & Control can read status and toggle autoSyncEnv.
    let status = dispatch(&hub, &control, "loginProfileSyncStatus", json!({})).await.expect("status");
    assert_eq!(status["autoSyncEnv"], true);

    let toggled = dispatch(&hub, &Caller::Local, "syncLoginProfilesEnv", json!({"autoSyncEnv": false}))
        .await
        .expect("toggle off");
    assert_eq!(toggled["autoSyncEnv"], false);
    assert!(toggled["backends"].is_array());

    // OAuth profile rejected from syncLoginProfilesEnv with 400.
    let acct_id = "deadbeef-0001";
    login_profiles::tests::insert(&hub.store, &[(acct_id, "codex")]);
    let err_oauth = dispatch(&hub, &control, "syncLoginProfilesEnv", json!({"profileIds": [acct_id]}))
        .await
        .expect_err("oauth rejected");
    let (status_code, msg) = error_status(&err_oauth);
    assert_eq!(status_code, StatusCode::BAD_REQUEST);
    assert!(msg.contains("oauth_auto_sync_forbidden"), "{msg}");

    // Release / reclaim ownership works via Control RPC and updates backends annotation.
    let released = dispatch(
        &hub,
        &control,
        "setOAuthLoginProfileOwnership",
        json!({"profileId": acct_id, "action": "release", "computerId": "oracle"}),
    )
    .await
    .expect("release");
    assert_eq!(released["usableLocally"], false);
    assert_eq!(released["ownership"]["assignedComputer"], "oracle");

    let codex_row =
        released["backends"].as_array().expect("backends").iter().find(|b| b["id"] == "codex").expect("codex");
    assert_eq!(codex_row["loginProfiles"][0]["delegated"], true);

    let reclaimed = dispatch(
        &hub,
        &Caller::Local,
        "setOAuthLoginProfileOwnership",
        json!({"profileId": acct_id, "action": "reclaim", "force": true}),
    )
    .await
    .expect("reclaim");
    assert_eq!(reclaimed["usableLocally"], true);

    // Invalid parameters fail cleanly with 400.
    let err_bad = dispatch(&hub, &Caller::Local, "pushOAuthLoginProfile", json!({"profileId": acct_id}))
        .await
        .expect_err("missing computerId");
    assert_eq!(error_status(&err_bad).0, StatusCode::BAD_REQUEST);

    let _ = std::fs::remove_dir_all(dir);
}
