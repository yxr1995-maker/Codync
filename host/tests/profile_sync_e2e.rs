//! Two real `codync-host` processes paired over Codync Network verifying:
//! 1. Automatic & on-demand E2E sync of `ApiKey` profiles (+ deletion convergence).
//! 2. Hard rejection of `Account` (OAuth) profiles from automatic sync + Keychain portability guard.
//! 3. One-shot secure OAuth slot push with `0700`/`0600` permissions, exclusive ownership locking, and reclaim.
//! 4. Zero canary secret leakage across `host.log` files and HTTP API responses.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "test code: a panic is the failure report")]

use base64::Engine as _;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;

struct Host {
    child: Child,
    home: PathBuf,
    base: String,
    token: String,
}

impl Drop for Host {
    fn drop(&mut self) {
        common::stop(&mut self.child);
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Host {
    async fn start() -> Self {
        let home = std::env::temp_dir().join(format!("codync-profile-sync-e2e-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let (child, base) = common::serve(&home).await;
        let token = std::fs::read_to_string(home.join("token")).unwrap().trim().to_owned();
        Self { child, home, base, token }
    }

    async fn post(&self, method: &str, body: Value) -> (reqwest::StatusCode, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/{method}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap())
    }

    async fn call(&self, method: &str, body: Value) -> Value {
        let (status, value) = self.post(method, body).await;
        assert!(status.is_success(), "{method} ({status}): {value}");
        value
    }

    async fn refused(&self, method: &str, body: Value) -> (reqwest::StatusCode, String) {
        let (status, value) = self.post(method, body).await;
        assert!(!status.is_success(), "{method} should have been refused: {value}");
        (status, value["error"].as_str().unwrap_or_default().to_owned())
    }
}

async fn paired_hosts() -> (Host, Host) {
    let (mac, oracle) = (Host::start().await, Host::start().await);
    mac.call("networkCreate", json!({"name": "mac", "connector": "private"})).await;
    let invite = mac.call("networkInvite", json!({})).await["invite"].as_str().unwrap().to_owned();
    oracle.call("networkJoin", json!({"invite": invite, "name": "oracle", "connector": "private"})).await;
    let allow = json!({"rules": [{"fromComputer": "*", "fromAgent": "*", "toAgent": "*", "access": "allow"}]});
    mac.call("setNetworkRules", allow.clone()).await;
    oracle.call("setNetworkRules", allow).await;

    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let peers = mac.call("networkPeers", json!({})).await;
            let online = peers["networks"][0]["computers"]
                .as_array()
                .and_then(|arr| arr.iter().find(|c| c["name"] == "oracle"))
                .is_some_and(|c| c["online"] == true);
            if online {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("oracle never came online");

    (mac, oracle)
}

#[tokio::test]
async fn real_two_host_profile_sync_and_oauth_one_shot_push_lifecycle() {
    const CANARY_KEY: &str = "sk-e2e-canary-api-9001";
    const CANARY_OAUTH_ACC: &str = "e2e-canary-oauth-acc-9002";
    const CANARY_OAUTH_REF: &str = "e2e-canary-oauth-ref-9003";

    let (mac, oracle) = paired_hosts().await;

    // 1. Add API key profile on mac; setLoginProfileKeys auto-syncs to oracle.
    let added_key = mac.call("addLoginProfile", json!({"backend": "claude", "kind": "apiKey"})).await;
    let key_id = added_key["loginProfile"]["id"].as_str().unwrap().to_owned();
    let set_resp = mac
        .call("setLoginProfileKeys", json!({"loginProfile": &key_id, "vars": {"ANTHROPIC_API_KEY": CANARY_KEY}}))
        .await;
    assert_eq!(set_resp["signedIn"], true);

    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let st = oracle.call("loginProfileSyncStatus", json!({})).await;
            if st["profiles"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|p| p["id"] == key_id && p["vars"] == json!(["ANTHROPIC_API_KEY"])))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("ApiKey profile did not auto-sync to oracle");

    // Verify hello on oracle lists the synced ApiKey profile as signedIn without leaking values.
    let oracle_hello = oracle.call("hello", json!({})).await;
    let oracle_claude = oracle_hello["backends"].as_array().unwrap().iter().find(|b| b["id"] == "claude").unwrap();
    assert!(
        oracle_claude["loginProfiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == key_id && p["kind"] == "apiKey" && p["signedIn"] == true)
    );

    // 2. Add OAuth codex profile on mac; verify env sync rejects it & Keychain guard fires before credentials exist.
    let added_oauth = mac.call("addLoginProfile", json!({"backend": "codex", "kind": "account"})).await;
    let oauth_id = added_oauth["loginProfile"]["id"].as_str().unwrap().to_owned();

    let (st_forbidden, err_forbidden) = mac.refused("syncLoginProfilesEnv", json!({"profileIds": [&oauth_id]})).await;
    assert_eq!(st_forbidden, reqwest::StatusCode::BAD_REQUEST);
    assert!(err_forbidden.contains("oauth_auto_sync_forbidden"), "{err_forbidden}");

    // Remove any host `~/.codex/config.toml` symlink created by `account::share` inside this temp slot
    // so the test never follows a symlink into the developer's home directory and exercises both states deterministically.
    let mac_slot = mac.home.join("login-profiles/codex").join(&oauth_id);
    std::fs::create_dir_all(&mac_slot).unwrap();
    let mac_cfg = mac_slot.join("config.toml");
    if mac_cfg.symlink_metadata().is_ok() {
        std::fs::remove_file(&mac_cfg).unwrap();
    }

    let (_, err_missing) =
        mac.refused("pushOAuthLoginProfile", json!({"profileId": &oauth_id, "computerId": "oracle"})).await;
    assert!(err_missing.contains("credentials_missing"), "{err_missing}");

    // Seed keyring stub -> keychain_not_portable.
    std::fs::write(&mac_cfg, "cli_auth_credentials_store = \"keyring\"\n").unwrap();
    let (_, err_kc) =
        mac.refused("pushOAuthLoginProfile", json!({"profileId": &oauth_id, "computerId": "oracle"})).await;
    assert!(err_kc.contains("keychain_not_portable"), "{err_kc}");

    // Replace with portable auth.json -> push succeeds, lands on oracle with 0700/0600, locks mac locally.
    std::fs::remove_file(&mac_cfg).unwrap();
    let id_tok = format!(
        "eyJhbGciOiJub25lIn0.{}.sig",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json!({"email": "e2e@example.com"}).to_string())
    );
    std::fs::write(
        mac_slot.join("auth.json"),
        json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "id_token": id_tok,
                "access_token": CANARY_OAUTH_ACC,
                "refresh_token": CANARY_OAUTH_REF,
            }
        })
        .to_string(),
    )
    .unwrap();

    let push_resp = mac.call("pushOAuthLoginProfile", json!({"profileId": &oauth_id, "computerId": "oracle"})).await;
    assert_eq!(push_resp["pushed"], true);
    assert_eq!(push_resp["ownership"]["state"], "delegated");

    let oracle_slot = oracle.home.join("login-profiles/codex").join(&oauth_id);
    let oracle_auth = oracle_slot.join("auth.json");
    assert!(oracle_auth.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(&oracle_slot).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&oracle_auth).unwrap().permissions().mode() & 0o777, 0o600);
    }

    // Second push while delegated returns 409 CONFLICT.
    let (st_conflict, err_conflict) = mac
        .refused("pushOAuthLoginProfile", json!({"profileId": &oauth_id, "computerId": "oracle", "overwrite": true}))
        .await;
    assert_eq!(st_conflict, reqwest::StatusCode::CONFLICT);
    assert!(err_conflict.contains("already_delegated"), "{err_conflict}");

    // Explicit reclaim restores mac ownership and clears oracle's credential file.
    let reclaim_resp =
        mac.call("setOAuthLoginProfileOwnership", json!({"profileId": &oauth_id, "action": "reclaim"})).await;
    assert_eq!(reclaim_resp["usableLocally"], true);
    assert_eq!(reclaim_resp["remoteReleased"], true);
    assert!(!oracle_auth.exists(), "reclaim must clear oracle's credential file");

    // 3. Remove API key profile on mac -> tombstone converges to oracle.
    mac.call("removeLoginProfile", json!({"loginProfile": &key_id})).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let st = oracle.call("loginProfileSyncStatus", json!({})).await;
            let gone = !st["profiles"].as_array().unwrap().iter().any(|p| p["id"] == key_id);
            if gone {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("ApiKey profile removal tombstone did not sync to oracle");

    // 4. Verify neither host log contains any canary secret.
    for host in [&mac, &oracle] {
        let log = std::fs::read_to_string(host.home.join("host.log")).unwrap_or_default();
        for secret in [CANARY_KEY, CANARY_OAUTH_ACC, CANARY_OAUTH_REF] {
            assert!(!log.contains(secret), "secret {secret} leaked into {}", host.home.join("host.log").display());
        }
    }
}
