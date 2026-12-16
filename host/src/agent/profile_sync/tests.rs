use super::*;
use crate::agent::fallback::pool;
use crate::agent::login_profiles::{self, Kind, Running};
use crate::hub::Hub;
use crate::remote::identity::Identity;
use crate::store::{BotConfig, Store};
use codync_network::{Connector, Node};
use serde_json::json;
use std::sync::{Arc, Mutex as StdMutex};
use tracing_subscriber::layer::SubscriberExt as _;

struct TestNodeEnv {
    root: PathBuf,
    hub_a: Arc<Hub>,
    hub_b: Arc<Hub>,
    _slot_a: Slot,
    _slot_b: Slot,
}

impl Drop for TestNodeEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn setup_two_nodes() -> TestNodeEnv {
    let root = std::env::temp_dir().join(format!("codync-profile-sync-test-{}", uuid::Uuid::new_v4()));
    let dir_a = root.join("mac");
    let dir_b = root.join("oracle");
    let peer_a = root.join("peer-mac");
    let peer_b = root.join("peer-oracle");
    fs::create_dir_all(&dir_a).expect("dir_a");
    fs::create_dir_all(&dir_b).expect("dir_b");

    let store_a = Store::open(&dir_a.join("host.db")).expect("store_a");
    let store_b = Store::open(&dir_b.join("host.db")).expect("store_b");
    *store_a.secret_key.locked() = Some(zeroize::Zeroizing::new(vec![11; 32]));
    *store_b.secret_key.locked() = Some(zeroize::Zeroizing::new(vec![22; 32]));

    let hub_a =
        Hub::new(store_a, "host-mac".into(), Identity::load_or_create(&dir_a).expect("id_a"), "tok-a".into(), 0);
    let hub_b =
        Hub::new(store_b, "host-oracle".into(), Identity::load_or_create(&dir_b).expect("id_b"), "tok-b".into(), 0);
    hub_a.profile_sync.set_slots_dir_for_test(dir_a.join("login-profiles"));
    hub_b.profile_sync.set_slots_dir_for_test(dir_b.join("login-profiles"));

    let (node_a, _rx_a) = Node::start(&peer_a, &Connector::Private).await.expect("node_a");
    let (node_b, _rx_b) = Node::start(&peer_b, &Connector::Private).await.expect("node_b");
    node_a.create("mac").expect("create network");
    let invite = node_a.invite().expect("invite");
    node_b.join(&invite, "oracle").await.expect("join network");
    node_a.peers().await.expect("peers_a");
    node_b.peers().await.expect("peers_b");
    node_a.set_network_name(Some("home".into()));
    node_b.set_network_name(Some("home".into()));
    node_a.set_default_access(codync_network::Access::Allow);
    node_b.set_default_access(codync_network::Access::Allow);

    let slot_a = crate::network::attach_test_node(&hub_a, "home", "home", node_a);
    let slot_b = crate::network::attach_test_node(&hub_b, "home", "home", node_b);
    slot_a.node.peers().await.expect("sync peers_a");
    slot_b.node.peers().await.expect("sync peers_b");

    TestNodeEnv { root, hub_a, hub_b, _slot_a: slot_a, _slot_b: slot_b }
}

async fn shutdown_env(env: &TestNodeEnv) {
    for slot in env.hub_a.network.slots() {
        slot.node.shutdown().await;
    }
    for slot in env.hub_b.network.slots() {
        slot.node.shutdown().await;
    }
    env.hub_a.shutdown().await;
    env.hub_b.shutdown().await;
}

fn insert_account(hub: &Hub, id: &str, agent: &str, signed_in: bool) {
    login_profiles::change(&hub.store, |all| {
        let others: Vec<Account> = all.iter().map(|p| p.account.clone()).collect();
        let mut acc = Account::new(id.to_owned(), agent, &others);
        acc.signed_in = signed_in;
        all.push(Profile { account: acc, kind: Kind::Account, vars: Vec::new() });
        Ok(())
    })
    .expect("insert account");
}

fn write_codex_slot(hub: &Hub, id: &str, access_tok: &str, refresh_tok: &str, email: &str) {
    let slot = hub.profile_sync.slots_dir().join("codex").join(id);
    fs::create_dir_all(&slot).expect("codex slot dir");
    let header = "eyJhbGciOiJub25lIn0";
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json!({"email": email}).to_string());
    let id_token = format!("{header}.{payload}.sig");
    let auth = json!({
        "auth_mode": "chatgpt",
        "tokens": {
            "id_token": id_token,
            "access_token": access_tok,
            "refresh_token": refresh_tok,
        }
    });
    fs::write(slot.join("auth.json"), auth.to_string()).expect("write codex auth.json");
}

fn has_error_code(err: &anyhow::Error, expected: &str) -> bool {
    err.downcast_ref::<ProfileSyncError>().is_some_and(|e| e.code == expected)
        || format!("{err:#}").contains(&format!("[{expected}]"))
}

#[tokio::test]
async fn env_profiles_sync_bidirectionally_with_version_convergence_and_tombstone_delete() {
    let env = setup_two_nodes().await;
    // Disable background auto-sync first so explicit sync assertions are deterministic, then re-enable to test auto-sync.
    sync_env(&env.hub_a, None, None, Some(false)).await.expect("disable auto sync a");
    sync_env(&env.hub_b, None, None, Some(false)).await.expect("disable auto sync b");

    let k1 = login_profiles::add(&env.hub_a.store, "claude", Kind::ApiKey).await.expect("add k1")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let v1 = json!({"ANTHROPIC_API_KEY": "sk-ant-mac-v1"});
    login_profiles::keys::set(&env.hub_a.store, &k1, v1.as_object().expect("obj"), &[]).await.expect("set k1");

    let k2 = login_profiles::add(&env.hub_b.store, "codex", Kind::ApiKey).await.expect("add k2")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let v2 = json!({"OPENAI_API_KEY": "sk-openai-oracle-v1"});
    login_profiles::keys::set(&env.hub_b.store, &k2, v2.as_object().expect("obj"), &[]).await.expect("set k2");

    // Bidirectional convergence in a single sync call.
    let res = sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("sync_env");
    assert_eq!(res["localApplied"], 1);
    assert_eq!(res["peers"][0]["remoteApplied"], 1);

    let b_env_for_k1 = login_profiles::env(&env.hub_b.store, "claude", Some(&k1)).expect("k1 on oracle").0;
    assert!(b_env_for_k1.contains(&("ANTHROPIC_API_KEY".into(), "sk-ant-mac-v1".into())));

    let a_env_for_k2 = login_profiles::env(&env.hub_a.store, "codex", Some(&k2)).expect("k2 on mac").0;
    assert!(a_env_for_k2.contains(&("OPENAI_API_KEY".into(), "sk-openai-oracle-v1".into())));

    // Updating k1 on oracle converges back to mac.
    let v1_updated = json!({"ANTHROPIC_API_KEY": "sk-ant-oracle-v2", "ANTHROPIC_BASE_URL": "https://proxy.example"});
    login_profiles::keys::set(&env.hub_b.store, &k1, v1_updated.as_object().expect("obj"), &[])
        .await
        .expect("update k1 on oracle");
    let res2 = sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("sync_env v2");
    assert_eq!(res2["localApplied"], 1);
    let a_env_v2 = login_profiles::env(&env.hub_a.store, "claude", Some(&k1)).expect("k1 v2 on mac").0;
    assert!(a_env_v2.contains(&("ANTHROPIC_API_KEY".into(), "sk-ant-oracle-v2".into())));
    assert!(a_env_v2.contains(&("ANTHROPIC_BASE_URL".into(), "https://proxy.example".into())));

    // Deleting k1 on mac propagates tombstone and removes k1 + vault entry on oracle.
    login_profiles::remove(&env.hub_a, &k1).await.expect("remove k1 on mac");
    let res3 = sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("sync tombstone");
    assert_eq!(res3["peers"][0]["remoteDeleted"], 1);
    assert!(login_profiles::find(&env.hub_b.store, &k1).is_err(), "k1 must be deleted on oracle");
    assert!(!crate::market::vault::saved(&env.hub_b.store, &format!("login-profile:{k1}")).expect("vault saved"));

    // Idempotent second sync makes zero changes.
    let res4 = sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("idempotent sync");
    assert_eq!(res4["localApplied"], 0);
    assert_eq!(res4["peers"][0]["remoteApplied"], 0);

    // Re-enable auto-sync: local mutation pushes newly added ApiKey profile automatically.
    sync_env(&env.hub_a, None, None, Some(true)).await.expect("enable auto sync a");
    let k3 = login_profiles::add(&env.hub_a.store, "cursor", Kind::ApiKey).await.expect("add k3")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let v3 = json!({"CURSOR_API_KEY": "sk-cursor-auto"});
    login_profiles::keys::set(&env.hub_a.store, &k3, v3.as_object().expect("obj"), &[]).await.expect("set k3");
    on_local_profile_mutated(&env.hub_a, &k3);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if login_profiles::find(&env.hub_b.store, &k3).is_ok_and(|p| p.account.signed_in) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("auto-sync did not propagate k3");

    shutdown_env(&env).await;
}

#[tokio::test]
async fn oauth_profiles_are_hard_rejected_from_env_sync_on_both_sender_and_receiver() {
    let env = setup_two_nodes().await;
    insert_account(&env.hub_a, "aaaa-0001", "codex", true);
    write_codex_slot(&env.hub_a, "aaaa-0001", "tok-a", "ref-a", "oauth@example.com");

    // 1. Explicit filter referencing an OAuth profile fails immediately.
    let err = sync_env(&env.hub_a, Some("oracle"), Some(&["aaaa-0001".into()]), None)
        .await
        .expect_err("OAuth profile must not enter env sync");
    assert!(has_error_code(&err, "oauth_auto_sync_forbidden"), "unexpected err: {err:#}");

    // 2. Full env sync excludes OAuth profiles and never creates them on receiver.
    let res = sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("sync excludes oauth");
    assert_eq!(res["excludedOAuthProfiles"], 1);
    assert!(login_profiles::find(&env.hub_b.store, "aaaa-0001").is_err(), "OAuth profile never auto-synced");

    // 3. Forged wire EnvSync carrying Kind::Account is rejected on receiver.
    let forged_account = json!({
        "op": "envSync",
        "protocolVersion": PROTOCOL_VERSION,
        "senderComputerId": env.hub_a.identity.computer_id(),
        "senderVersionClock": 99,
        "items": [{
            "kind": "account",
            "profileId": "aaaa-0002",
            "agent": "codex",
            "version": 99,
            "updatedAtMs": now_ms(),
            "originComputerId": "evil",
            "deleted": false
        }]
    });
    let err_wire = handle_incoming(
        &env.hub_b,
        ProfileSyncRequest {
            peer: env.hub_a.network.slots()[0].node.id(),
            computer: "mac".into(),
            payload: forged_account,
        },
    )
    .await
    .expect_err("forged Kind::Account in EnvSync must fail");
    assert!(has_error_code(&err_wire, "oauth_auto_sync_forbidden"), "{err_wire:#}");

    // 4. Forged wire EnvSync attempting to overwrite a local OAuth profile with Kind::ApiKey is rejected.
    insert_account(&env.hub_b, "bbbb-0001", "claude", true);
    let forged_collision = json!({
        "op": "envSync",
        "protocolVersion": PROTOCOL_VERSION,
        "senderComputerId": env.hub_a.identity.computer_id(),
        "senderVersionClock": 99,
        "items": [{
            "kind": "apiKey",
            "profileId": "bbbb-0001",
            "agent": "claude",
            "version": 99,
            "updatedAtMs": now_ms(),
            "originComputerId": "evil",
            "deleted": false,
            "vars": {"ANTHROPIC_API_KEY": "sk-bad"}
        }]
    });
    let err_col = handle_incoming(
        &env.hub_b,
        ProfileSyncRequest {
            peer: env.hub_a.network.slots()[0].node.id(),
            computer: "mac".into(),
            payload: forged_collision,
        },
    )
    .await
    .expect_err("EnvSync colliding with OAuth slot must fail");
    assert!(has_error_code(&err_col, "kind_mismatch"), "{err_col:#}");

    shutdown_env(&env).await;
}

#[tokio::test]
async fn oauth_one_shot_push_lands_atomically_with_strict_permissions_and_supports_all_portable_agents() {
    let env = setup_two_nodes().await;

    // 1. Codex portable OAuth push.
    insert_account(&env.hub_a, "c0de-0001", "codex", true);
    write_codex_slot(&env.hub_a, "c0de-0001", "codex-acc-tok", "codex-ref-tok", "codex@example.com");

    let pushed = push_oauth(&env.hub_a, "c0de-0001", "oracle", None, false).await.expect("push codex");
    assert_eq!(pushed["pushed"], true);
    assert_eq!(pushed["filesWritten"], 1);
    assert_eq!(pushed["email"], "codex@example.com");

    let landed_dir = env.hub_b.profile_sync.slots_dir().join("codex").join("c0de-0001");
    let landed_file = landed_dir.join("auth.json");
    assert!(landed_file.is_file());
    assert_eq!(
        fs::read(&landed_file).expect("read landed"),
        fs::read(env.hub_a.profile_sync.slots_dir().join("codex").join("c0de-0001").join("auth.json")).expect("src")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&landed_dir).expect("dir meta").permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&landed_file).expect("file meta").permissions().mode() & 0o777, 0o600);
    }
    let leftover_tmp = fs::read_dir(&landed_dir).expect("read_dir").filter_map(Result::ok).any(|e| {
        let name = e.file_name();
        let s = name.to_string_lossy();
        s.starts_with(".codync-sync-") && s.ends_with(".tmp")
    });
    assert!(!leftover_tmp, "no leftover staging tmp files");
    let remote_prof = login_profiles::find(&env.hub_b.store, "c0de-0001").expect("remote profile");
    assert!(remote_prof.account.signed_in);
    assert_eq!(remote_prof.account.email.as_deref(), Some("codex@example.com"));

    // 2. Claude portable OAuth push + overwrite protection.
    insert_account(&env.hub_a, "c1a0-0001", "claude", true);
    let claude_src = env.hub_a.profile_sync.slots_dir().join("claude").join("c1a0-0001");
    fs::create_dir_all(&claude_src).expect("claude src");
    fs::write(claude_src.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"tok"}}"#).expect("creds");
    fs::write(claude_src.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"claude@example.com"}}"#)
        .expect("meta");
    push_oauth(&env.hub_a, "c1a0-0001", "oracle", Some("c1a0-9999"), false).await.expect("push claude");
    let claude_dst = env.hub_b.profile_sync.slots_dir().join("claude").join("c1a0-9999");
    assert!(claude_dst.join(".credentials.json").is_file());
    assert!(claude_dst.join(".claude.json").is_file());

    // Pushing into the same signed-in target slot without overwrite fails with slot_occupied.
    insert_account(&env.hub_a, "c1a0-0002", "claude", true);
    let claude_src2 = env.hub_a.profile_sync.slots_dir().join("claude").join("c1a0-0002");
    fs::create_dir_all(&claude_src2).expect("claude src2");
    fs::write(claude_src2.join(".credentials.json"), r#"{"claudeAiOauth":{"accessToken":"tok2"}}"#).expect("creds2");
    let occ_err = push_oauth(&env.hub_a, "c1a0-0002", "oracle", Some("c1a0-9999"), false)
        .await
        .expect_err("slot_occupied expected");
    assert!(has_error_code(&occ_err, "slot_occupied"), "{occ_err:#}");
    push_oauth(&env.hub_a, "c1a0-0002", "oracle", Some("c1a0-9999"), true).await.expect("overwrite=true works");

    // 3. Antigravity & Gemini nested paths land with 0700 parent dirs & 0600 files.
    insert_account(&env.hub_a, "a971-0001", "antigravity", true);
    let agy_src = env.hub_a.profile_sync.slots_dir().join("antigravity").join("a971-0001").join("antigravity-acp");
    fs::create_dir_all(&agy_src).expect("agy src");
    fs::write(agy_src.join("antigravity-oauth-token"), "agy-token-payload").expect("agy token");
    push_oauth(&env.hub_a, "a971-0001", "oracle", None, false).await.expect("push antigravity");
    let agy_dst_sub = env.hub_b.profile_sync.slots_dir().join("antigravity").join("a971-0001").join("antigravity-acp");
    assert!(agy_dst_sub.join("antigravity-oauth-token").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(&agy_dst_sub).expect("sub meta").permissions().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(agy_dst_sub.join("antigravity-oauth-token")).expect("tok meta").permissions().mode() & 0o777,
            0o600
        );
    }

    insert_account(&env.hub_a, "9e31-0001", "gemini", true);
    let gem_src = env.hub_a.profile_sync.slots_dir().join("gemini").join("9e31-0001").join(".gemini");
    fs::create_dir_all(&gem_src).expect("gem src");
    fs::write(gem_src.join("oauth_creds.json"), r#"{"refresh_token":"gem-ref"}"#).expect("gem creds");
    push_oauth(&env.hub_a, "9e31-0001", "oracle", None, false).await.expect("push gemini");
    assert!(
        env.hub_b.profile_sync.slots_dir().join("gemini").join("9e31-0001").join(".gemini/oauth_creds.json").is_file()
    );

    shutdown_env(&env).await;
}

#[tokio::test]
async fn oauth_push_rejects_path_traversal_symlink_escape_disallowed_files_and_oversized_bundles() {
    let env = setup_two_nodes().await;
    let peer_id = env.hub_a.network.slots()[0].node.id();
    let sender_cid = env.hub_a.identity.computer_id();

    let send_raw = |slot_id: &str, agent: &str, files: Vec<Value>| {
        let hub_b = env.hub_b.clone();
        let sender_cid = sender_cid.clone();
        let payload = json!({
            "op": "oAuthPush",
            "protocolVersion": PROTOCOL_VERSION,
            "senderComputerId": sender_cid,
            "sourceProfileId": "aaaa-0001",
            "targetSlotId": slot_id,
            "agent": agent,
            "overwrite": true,
            "files": files,
        });
        async move { handle_incoming(&hub_b, ProfileSyncRequest { peer: peer_id, computer: "mac".into(), payload }).await }
    };

    let valid_bytes = br#"{"tokens":{"refresh_token":"rt"}}"#;
    let valid_file = |rel: &str, bytes: &[u8]| {
        json!({
            "relPath": rel,
            "contentB64": STANDARD.encode(bytes),
            "sha256": sha256_hex(bytes),
        })
    };

    // Path traversal & disallowed file paths.
    for bad_rel in ["../escape.json", "sub/../../escape.json", "/etc/passwd", "a\\auth.json", "settings.json"] {
        let err = send_raw("deadbeef-01", "codex", vec![valid_file(bad_rel, valid_bytes)])
            .await
            .expect_err("bad rel_path must fail");
        assert!(has_error_code(&err, "invalid_path"), "{bad_rel}: {err:#}");
    }

    // Invalid slot IDs.
    for bad_slot in ["../bad", "bad/slot", "slot_z", ""] {
        let err = send_raw(bad_slot, "codex", vec![valid_file("auth.json", valid_bytes)])
            .await
            .expect_err("bad slot id must fail");
        assert!(has_error_code(&err, "invalid_profile_id"), "{bad_slot}: {err:#}");
    }

    // Oversized single file and oversized bundle.
    let too_big_file = vec![b'a'; MAX_OAUTH_FILE_BYTES + 1];
    let err_big = send_raw(
        "deadbeef-01",
        "antigravity",
        vec![valid_file("antigravity-acp/antigravity-oauth-token", &too_big_file)],
    )
    .await
    .expect_err("oversized file must fail");
    assert!(has_error_code(&err_big, "payload_too_large"), "{err_big:#}");

    let chunk = vec![b'b'; 200 * 1024];
    let err_bundle = send_raw(
        "deadbeef-01",
        "antigravity",
        vec![
            valid_file("antigravity-acp/antigravity-oauth-token", &chunk),
            valid_file("antigravity-acp/jetski-cli-oauth-token", &chunk),
            valid_file("antigravity-acp/acp_token.json", &chunk),
        ],
    )
    .await
    .expect_err("oversized bundle must fail");
    assert!(has_error_code(&err_bundle, "payload_too_large"), "{err_bundle:#}");

    // Checksum mismatch.
    let err_sum = send_raw(
        "deadbeef-01",
        "codex",
        vec![json!({
            "relPath": "auth.json",
            "contentB64": STANDARD.encode(valid_bytes),
            "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
        })],
    )
    .await
    .expect_err("checksum mismatch must fail");
    assert!(has_error_code(&err_sum, "invalid_path"), "{err_sum:#}");
    assert!(
        !env.hub_b.profile_sync.slots_dir().join("codex").join("deadbeef-01").exists(),
        "rejected OAuth bundles must not leave empty slot directories behind"
    );

    // Symlink attacks on receiver and sender (Unix).
    #[cfg(unix)]
    {
        let victim_dir = env.root.join("outside-victim");
        fs::create_dir_all(&victim_dir).expect("victim dir");
        let victim_file = victim_dir.join("secret.txt");
        fs::write(&victim_file, "DO_NOT_OVERWRITE").expect("victim file");

        // 1. Symlinked target file on receiver.
        let recv_slot = env.hub_b.profile_sync.slots_dir().join("codex").join("deadbeef-02");
        fs::create_dir_all(&recv_slot).expect("recv slot");
        std::os::unix::fs::symlink(&victim_file, recv_slot.join("auth.json")).expect("symlink target");
        let err_sym1 = send_raw("deadbeef-02", "codex", vec![valid_file("auth.json", valid_bytes)])
            .await
            .expect_err("symlinked target must fail");
        assert!(has_error_code(&err_sym1, "symlink_not_allowed"), "{err_sym1:#}");
        assert_eq!(fs::read_to_string(&victim_file).expect("victim preserved"), "DO_NOT_OVERWRITE");

        // 2. Symlinked intermediate dir on receiver.
        let agy_slot = env.hub_b.profile_sync.slots_dir().join("antigravity").join("deadbeef-03");
        fs::create_dir_all(&agy_slot).expect("agy slot");
        std::os::unix::fs::symlink(&victim_dir, agy_slot.join("antigravity-acp")).expect("symlink subdir");
        let err_sym2 = send_raw(
            "deadbeef-03",
            "antigravity",
            vec![valid_file("antigravity-acp/antigravity-oauth-token", b"token-bytes")],
        )
        .await
        .expect_err("symlinked subdir must fail");
        assert!(has_error_code(&err_sym2, "symlink_not_allowed"), "{err_sym2:#}");

        // 3. Symlinked slot dir on receiver.
        let sym_slot = env.hub_b.profile_sync.slots_dir().join("codex").join("deadbeef-04");
        std::os::unix::fs::symlink(&victim_dir, &sym_slot).expect("symlink slot dir");
        let err_sym3 = send_raw("deadbeef-04", "codex", vec![valid_file("auth.json", valid_bytes)])
            .await
            .expect_err("symlinked slot dir must fail");
        assert!(has_error_code(&err_sym3, "symlink_not_allowed"), "{err_sym3:#}");

        // 4. Symlinked credential file on sender.
        insert_account(&env.hub_a, "deadbeef-05", "codex", true);
        let send_slot = env.hub_a.profile_sync.slots_dir().join("codex").join("deadbeef-05");
        fs::create_dir_all(&send_slot).expect("send slot");
        std::os::unix::fs::symlink(&victim_file, send_slot.join("auth.json")).expect("symlink sender");
        let err_sym4 =
            push_oauth(&env.hub_a, "deadbeef-05", "oracle", None, false).await.expect_err("sender symlink must fail");
        assert!(has_error_code(&err_sym4, "symlink_not_allowed"), "{err_sym4:#}");
    }

    shutdown_env(&env).await;
}

#[tokio::test]
async fn keychain_portability_guard_rejects_non_portable_slots_with_actionable_hints() {
    let env = setup_two_nodes().await;

    // 1. Unsigned empty slot -> credentials_missing.
    insert_account(&env.hub_a, "e397-0001", "claude", false);
    let err_empty = push_oauth(&env.hub_a, "e397-0001", "oracle", None, false).await.expect_err("empty slot rejected");
    assert!(has_error_code(&err_empty, "credentials_missing"), "{err_empty:#}");

    // 2. Claude signed in without .credentials.json -> keychain_not_portable.
    insert_account(&env.hub_a, "c1a0-4e4c", "claude", true);
    let claude_dir = env.hub_a.profile_sync.slots_dir().join("claude").join("c1a0-4e4c");
    fs::create_dir_all(&claude_dir).expect("claude_dir");
    fs::write(claude_dir.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"kc@example.com"}}"#).expect("meta");
    let err_claude =
        push_oauth(&env.hub_a, "c1a0-4e4c", "oracle", None, false).await.expect_err("claude keychain rejected");
    assert!(has_error_code(&err_claude, "keychain_not_portable"), "{err_claude:#}");
    assert!(err_claude.to_string().contains(".credentials.json"), "{err_claude:#}");

    // 3. Codex configured for keyring -> keychain_not_portable.
    insert_account(&env.hub_a, "c0de-4e4c", "codex", true);
    let codex_dir = env.hub_a.profile_sync.slots_dir().join("codex").join("c0de-4e4c");
    fs::create_dir_all(&codex_dir).expect("codex_dir");
    fs::write(codex_dir.join("config.toml"), "cli_auth_credentials_store = \"keyring\"\n").expect("cfg");
    fs::write(codex_dir.join("auth.json"), r#"{"auth_mode":"keyring"}"#).expect("keyring stub");
    let err_codex =
        push_oauth(&env.hub_a, "c0de-4e4c", "oracle", None, false).await.expect_err("codex keyring rejected");
    assert!(has_error_code(&err_codex, "keychain_not_portable"), "{err_codex:#}");
    assert!(err_codex.to_string().contains("cli_auth_credentials_store"), "{err_codex:#}");

    // Also detect shared symlinked config.toml (`slot::share`) with missing auth.json as keychain_not_portable.
    #[cfg(unix)]
    {
        insert_account(&env.hub_a, "c0de-5e5c", "codex", false);
        let shared_cfg = env.root.join("shared-codex-config.toml");
        fs::write(&shared_cfg, "cli_auth_credentials_store = \"keyring\"\n").expect("shared cfg");
        let sym_codex_dir = env.hub_a.profile_sync.slots_dir().join("codex").join("c0de-5e5c");
        fs::create_dir_all(&sym_codex_dir).expect("sym_codex_dir");
        std::os::unix::fs::symlink(&shared_cfg, sym_codex_dir.join("config.toml")).expect("symlink cfg");
        let err_codex_sym = push_oauth(&env.hub_a, "c0de-5e5c", "oracle", None, false)
            .await
            .expect_err("codex shared keyring config rejected");
        assert!(has_error_code(&err_codex_sym, "keychain_not_portable"), "{err_codex_sym:#}");
    }

    // 4. Gemini signed in without oauth_creds.json -> keychain_not_portable.
    insert_account(&env.hub_a, "9e31-4e4c", "gemini", true);
    let gem_dir = env.hub_a.profile_sync.slots_dir().join("gemini").join("9e31-4e4c").join(".gemini");
    fs::create_dir_all(&gem_dir).expect("gem_dir");
    fs::write(gem_dir.join("google_accounts.json"), r#"{"active":"g@example.com"}"#).expect("gem meta");
    let err_gem = push_oauth(&env.hub_a, "9e31-4e4c", "oracle", None, false)
        .await
        .expect_err("gemini encrypted storage rejected");
    assert!(has_error_code(&err_gem, "keychain_not_portable"), "{err_gem:#}");
    assert!(err_gem.to_string().contains("GEMINI_FORCE_ENCRYPTED_FILE_STORAGE"), "{err_gem:#}");

    // 5. Antigravity signed in without token file -> keychain_not_portable.
    insert_account(&env.hub_a, "a971-4e4c", "antigravity", true);
    let err_agy =
        push_oauth(&env.hub_a, "a971-4e4c", "oracle", None, false).await.expect_err("antigravity keychain rejected");
    assert!(has_error_code(&err_agy, "keychain_not_portable"), "{err_agy:#}");
    assert!(err_agy.to_string().contains("AGY_CLI_FORCE_FILE_TOKEN_STORAGE"), "{err_agy:#}");

    shutdown_env(&env).await;
}

#[tokio::test]
async fn exclusive_ownership_guard_blocks_local_fallback_and_sessions_until_explicit_reclaim() {
    let env = setup_two_nodes().await;
    insert_account(&env.hub_a, "deadbeef-02", "codex", true);
    write_codex_slot(&env.hub_a, "deadbeef-02", "acc-tok", "ref-tok", "owner@example.com");

    // Before push: usable locally and included in fallback rotation + usage rows.
    assert_eq!(login_profiles::usable_for_backend(&env.hub_a.store, "codex").len(), 1);
    assert_eq!(login_profiles::usage_rows(&env.hub_a.store, "codex").1.len(), 1);

    let bot_cfg: BotConfig = serde_json::from_value(json!({
        "id": "b1",
        "name": "B1",
        "backend": "codex",
        "fallbacks": [{"backend": "claude"}]
    }))
    .expect("bot");
    let before_chain = pool::chain_after_zero(&env.hub_a.store, &bot_cfg);
    assert!(before_chain.iter().any(|s| s.login_profile.as_deref() == Some("deadbeef-02")));

    // Push OAuth slot to oracle -> mac becomes Delegated.
    push_oauth(&env.hub_a, "deadbeef-02", "oracle", None, false).await.expect("push oauth");

    assert!(login_profiles::usable_for_backend(&env.hub_a.store, "codex").is_empty());
    assert!(login_profiles::usage_rows(&env.hub_a.store, "codex").1.is_empty());

    // Both auto-discovery and explicit rotate.<bot> pool exclude the delegated slot.
    let after_auto = pool::chain_after_zero(&env.hub_a.store, &bot_cfg);
    assert!(!after_auto.iter().any(|s| s.login_profile.as_deref() == Some("deadbeef-02")));

    env.hub_a
        .store
        .kv_set("rotate.b1", &json!({"enabled": true, "profiles": ["deadbeef-02", ""]}).to_string())
        .expect("set explicit rotate");
    let after_explicit = pool::chain_after_zero(&env.hub_a.store, &bot_cfg);
    assert!(!after_explicit.iter().any(|s| s.login_profile.as_deref() == Some("deadbeef-02")));

    // Local env / prepare / hold refuse delegated slot.
    let err_env = login_profiles::env(&env.hub_a.store, "codex", Some("deadbeef-02")).err().expect("env refused");
    assert!(has_error_code(&err_env, "already_delegated"), "{err_env:#}");
    let err_prep =
        login_profiles::prepare(&env.hub_a, "codex", Some("deadbeef-02")).await.err().expect("prepare refused");
    assert!(has_error_code(&err_prep, "already_delegated"), "{err_prep:#}");
    let err_hold = login_profiles::hold(&env.hub_a.store, "codex", Some("deadbeef-02")).err().expect("hold refused");
    assert!(has_error_code(&err_hold, "already_delegated"), "{err_hold:#}");

    // Second push while delegated is refused.
    let err_repushed = push_oauth(&env.hub_a, "deadbeef-02", "oracle", None, true).await.expect_err("re-push refused");
    assert!(has_error_code(&err_repushed, "already_delegated"), "{err_repushed:#}");

    // F2: Removing a delegated OAuth profile is refused so local CLI logout cannot revoke the remote active session.
    let err_remove = login_profiles::remove(&env.hub_a, "deadbeef-02")
        .await
        .expect_err("removing delegated OAuth profile must be refused");
    assert!(has_error_code(&err_remove, "already_delegated"), "{err_remove:#}");
    assert_eq!(crate::api::error_status(&err_remove).0, axum::http::StatusCode::CONFLICT);
    assert!(env.hub_a.profile_sync.slots_dir().join("codex/deadbeef-02/auth.json").is_file());
    assert!(env.hub_b.profile_sync.slots_dir().join("codex/deadbeef-02/auth.json").is_file());

    // Annotate exposes delegated flag + assignedComputer.
    let mut agents = vec![json!({"id": "codex"})];
    login_profiles::annotate(&env.hub_a.store, &mut agents);
    assert_eq!(agents[0]["loginProfiles"][0]["delegated"], true);
    assert_eq!(agents[0]["loginProfiles"][0]["assignedComputer"], "oracle");

    // Reclaim switches ownership back to mac and clears oracle's credential file.
    let reclaimed =
        set_oauth_ownership(&env.hub_a, "deadbeef-02", "reclaim", None, false, true).await.expect("reclaim");
    assert_eq!(reclaimed["usableLocally"], true);
    assert_eq!(reclaimed["remoteReleased"], true);

    assert!(
        !env.hub_b.profile_sync.slots_dir().join("codex/deadbeef-02/auth.json").exists(),
        "oracle credentials cleared on reclaim"
    );
    assert!(!login_profiles::find(&env.hub_b.store, "deadbeef-02").expect("remote row").account.signed_in);
    assert!(is_delegated(&env.hub_b.store, "deadbeef-02"));

    assert_eq!(login_profiles::usable_for_backend(&env.hub_a.store, "codex").len(), 1);
    assert!(login_profiles::env(&env.hub_a.store, "codex", Some("deadbeef-02")).is_ok());

    // Releasing while a Running guard is active is refused.
    let running = Running::on("deadbeef-02");
    let err_busy = set_oauth_ownership(&env.hub_a, "deadbeef-02", "release", Some("oracle"), false, true)
        .await
        .expect_err("busy slot cannot release");
    assert!(has_error_code(&err_busy, "slot_in_use"), "{err_busy:#}");
    drop(running);

    // Manual release then offline reclaim requires force=true.
    set_oauth_ownership(&env.hub_a, "deadbeef-02", "release", Some("oracle"), false, true).await.expect("release");
    for slot in env.hub_b.network.slots() {
        slot.node.shutdown().await;
    }
    let _ = env.hub_a.network.slots()[0].node.peers().await;
    let err_offline = set_oauth_ownership(&env.hub_a, "deadbeef-02", "reclaim", None, false, true)
        .await
        .expect_err("offline reclaim without force fails");
    assert!(has_error_code(&err_offline, "remote_unreachable"), "{err_offline:#}");
    let forced =
        set_oauth_ownership(&env.hub_a, "deadbeef-02", "reclaim", None, true, true).await.expect("forced reclaim");
    assert_eq!(forced["usableLocally"], true);
    assert_eq!(forced["remoteReleased"], false);

    shutdown_env(&env).await;
}

struct CaptureVisitor<'a>(&'a mut String);

impl tracing::field::Visit for CaptureVisitor<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

struct CaptureLayer(Arc<StdMutex<String>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CaptureLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
        let mut buf = String::new();
        event.record(&mut CaptureVisitor(&mut buf));
        let mut guard = self.0.locked();
        guard.push_str(&buf);
        guard.push('\n');
    }
}

#[tokio::test]
async fn logs_errors_responses_and_kv_never_leak_canary_secrets() {
    const CANARY_API: &str = "CANARY-API-SECRET-778899";
    const CANARY_OAUTH_ACC: &str = "CANARY-OAUTH-ACCESS-445566";
    const CANARY_OAUTH_REF: &str = "CANARY-OAUTH-REFRESH-112233";

    let captured = Arc::new(StdMutex::new(String::new()));
    let subscriber = tracing_subscriber::registry().with(CaptureLayer(captured.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);

    let env = setup_two_nodes().await;

    let k1 = login_profiles::add(&env.hub_a.store, "claude", Kind::ApiKey).await.expect("add k1")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let typed = json!({"ANTHROPIC_API_KEY": CANARY_API});
    login_profiles::keys::set(&env.hub_a.store, &k1, typed.as_object().expect("obj"), &[]).await.expect("set key");

    insert_account(&env.hub_a, "c0de-7777", "codex", true);
    write_codex_slot(&env.hub_a, "c0de-7777", CANARY_OAUTH_ACC, CANARY_OAUTH_REF, "canary@example.com");

    let sync_resp = sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("sync");
    let push_resp = push_oauth(&env.hub_a, "c0de-7777", "oracle", None, false).await.expect("push");
    let status_a = status(&env.hub_a, None).expect("status a");
    let status_b = status(&env.hub_b, None).expect("status b");

    // Also exercise an error path (slot_occupied) to confirm error text is clean too.
    insert_account(&env.hub_a, "c0de-8888", "codex", true);
    write_codex_slot(&env.hub_a, "c0de-8888", CANARY_OAUTH_ACC, CANARY_OAUTH_REF, "canary2@example.com");
    let occ_err = push_oauth(&env.hub_a, "c0de-8888", "oracle", Some("c0de-7777"), false)
        .await
        .expect_err("slot occupied")
        .to_string();

    let logs = captured.locked().clone();
    let kv_a = env.hub_a.store.kv_get(KV_SYNC_STATE).unwrap_or_default();
    let kv_b = env.hub_b.store.kv_get(KV_SYNC_STATE).unwrap_or_default();
    let combined = format!("{logs}\n{sync_resp}\n{push_resp}\n{status_a}\n{status_b}\n{occ_err}\n{kv_a}\n{kv_b}");

    for secret in [CANARY_API, CANARY_OAUTH_ACC, CANARY_OAUTH_REF] {
        assert!(!combined.contains(secret), "secret {secret} leaked in logs/responses/kv!");
    }

    shutdown_env(&env).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn managed_cloud_host_with_proxied_keys_never_wipes_initiator_api_keys() {
    let env = setup_two_nodes().await;
    sync_env(&env.hub_a, None, None, Some(false)).await.expect("disable auto sync a");
    sync_env(&env.hub_b, None, None, Some(false)).await.expect("disable auto sync b");

    let keeper = crate::keeper::tests::test_keeper();
    keeper.manage(&env.hub_b.store);
    *env.hub_b.store.secret_key.locked() = None;

    let k1 = login_profiles::add(&env.hub_a.store, "claude", Kind::ApiKey).await.expect("add k1")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let v1 = json!({"ANTHROPIC_API_KEY": "sk-ant-initiator-only"});
    login_profiles::keys::set(&env.hub_a.store, &k1, v1.as_object().expect("obj"), &[]).await.expect("set k1");

    let k2 = login_profiles::add(&env.hub_a.store, "claude", Kind::ApiKey).await.expect("add k2")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let v2 = json!({"ANTHROPIC_API_KEY": "sk-ant-mixed", "CUSTOM_NON_PROXY": "keep-value"});
    login_profiles::keys::set(&env.hub_a.store, &k2, v2.as_object().expect("obj"), &[]).await.expect("set k2");

    // 1. mac pushes k1 & k2 to managed cloud host oracle: keeper takes ANTHROPIC_API_KEY, leaving `{}` / partial visible map.
    sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("initial sync mac->oracle");
    let rec1 = keeper
        .keeper
        .record(&format!("login-profile:{k1}:ANTHROPIC_API_KEY"))
        .expect("keeper read k1")
        .expect("k1 in keeper");
    assert_eq!(rec1.headers.get("x-api-key").map(String::as_str), Some("sk-ant-initiator-only"));
    assert!(login_profiles::keys::export_vars(&env.hub_b.store, &k1).expect("b visible k1").is_empty());
    let b_k2_visible = login_profiles::keys::export_vars(&env.hub_b.store, &k2).expect("b visible k2");
    assert_eq!(b_k2_visible.get("CUSTOM_NON_PROXY").map(String::as_str), Some("keep-value"));
    assert!(!b_k2_visible.contains_key("ANTHROPIC_API_KEY"));

    let clock_after_first = read_state(&env.hub_b.store).version_clock;

    // 2. Calling status & re-syncing in BOTH directions must not bump oracle's clock or wipe mac's keys.
    let status_b = status(&env.hub_b, None).expect("status oracle");
    assert_eq!(status_b["profiles"].as_array().expect("profiles").len(), 2);
    sync_env(&env.hub_b, Some("mac"), None, None).await.expect("reverse sync oracle->mac");
    sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("second sync mac->oracle");

    assert_eq!(read_state(&env.hub_b.store).version_clock, clock_after_first);
    assert_eq!(
        login_profiles::keys::export_vars(&env.hub_a.store, &k1).expect("mac k1").get("ANTHROPIC_API_KEY"),
        Some(&"sk-ant-initiator-only".to_owned())
    );
    let mac_k2 = login_profiles::keys::export_vars(&env.hub_a.store, &k2).expect("mac k2");
    assert_eq!(mac_k2.get("ANTHROPIC_API_KEY").map(String::as_str), Some("sk-ant-mixed"));
    assert_eq!(mac_k2.get("CUSTOM_NON_PROXY").map(String::as_str), Some("keep-value"));

    // 3. Initiator rotation still overwrites oracle's keeper cleanly.
    let v1_next = json!({"ANTHROPIC_API_KEY": "sk-ant-rotated-v2"});
    login_profiles::keys::set(&env.hub_a.store, &k1, v1_next.as_object().expect("obj"), &[]).await.expect("rotate k1");
    sync_env(&env.hub_a, Some("oracle"), None, None).await.expect("sync rotated k1");
    let rec1_v2 = keeper
        .keeper
        .record(&format!("login-profile:{k1}:ANTHROPIC_API_KEY"))
        .expect("keeper read v2")
        .expect("k1 v2 in keeper");
    assert_eq!(rec1_v2.headers.get("x-api-key").map(String::as_str), Some("sk-ant-rotated-v2"));

    shutdown_env(&env).await;
}

#[tokio::test]
async fn concurrent_oauth_pushes_on_same_slot_allow_only_one_and_reject_second_with_conflict() {
    let env = setup_two_nodes().await;
    insert_account(&env.hub_a, "c0de-c0c0", "codex", true);
    write_codex_slot(&env.hub_a, "c0de-c0c0", "acc-tok", "ref-tok", "race@example.com");

    let (res_a, res_b) = tokio::join!(
        push_oauth(&env.hub_a, "c0de-c0c0", "oracle", Some("c0de-aa01"), false),
        push_oauth(&env.hub_a, "c0de-c0c0", "oracle", Some("c0de-bb02"), false)
    );
    let successes = [res_a.is_ok(), res_b.is_ok()].into_iter().filter(|ok| *ok).count();
    assert_eq!(successes, 1, "only one concurrent OAuth push may win: {res_a:?} / {res_b:?}");
    let err = res_a.err().or_else(|| res_b.err()).expect("one push must lose");
    assert_eq!(crate::api::error_status(&err).0, axum::http::StatusCode::CONFLICT);
    assert!(
        has_error_code(&err, "slot_in_use") || has_error_code(&err, "already_delegated"),
        "expected slot_in_use or already_delegated, got: {err:#}"
    );
    assert!(!env.hub_a.profile_sync.is_oauth_slot_in_flight("codex", "c0de-c0c0"));

    let slot_aa = env.hub_b.profile_sync.slots_dir().join("codex/c0de-aa01/auth.json").is_file();
    let slot_bb = env.hub_b.profile_sync.slots_dir().join("codex/c0de-bb02/auth.json").is_file();
    assert_ne!(slot_aa, slot_bb, "exactly one target slot must land on oracle");

    // Receiver also enforces per-slot serialization against concurrent incoming OAuth pushes.
    let held = env.hub_b.profile_sync.try_acquire_oauth_slot("codex", "c0de-5555").expect("hold receiver slot");
    insert_account(&env.hub_a, "c0de-5555", "codex", true);
    write_codex_slot(&env.hub_a, "c0de-5555", "acc-tok2", "ref-tok2", "recv@example.com");
    let err_recv = push_oauth(&env.hub_a, "c0de-5555", "oracle", None, false)
        .await
        .expect_err("receiver concurrent push must be refused");
    assert!(has_error_code(&err_recv, "slot_in_use"), "{err_recv:#}");
    assert!(!env.hub_a.profile_sync.is_oauth_slot_in_flight("codex", "c0de-5555"));
    drop(held);
    push_oauth(&env.hub_a, "c0de-5555", "oracle", None, false).await.expect("push after guard drop");

    shutdown_env(&env).await;
}

#[test]
fn oauth_atomic_write_cleans_up_temp_files_on_partial_write_or_sync_failure() {
    let root = std::env::temp_dir().join(format!("codync-atomic-cleanup-{}", uuid::Uuid::new_v4()));
    let cred_bytes = br#"{"claudeAiOauth":{"accessToken":"partial-secret-1"}}"#;
    let meta_bytes = br#"{"oauthAccount":{"emailAddress":"partial@example.com"}}"#;
    let bundle = vec![
        OAuthBundleFile {
            rel_path: ".credentials.json".into(),
            content_b64: STANDARD.encode(cred_bytes),
            sha256: sha256_hex(cred_bytes),
        },
        OAuthBundleFile {
            rel_path: ".claude.json".into(),
            content_b64: STANDARD.encode(meta_bytes),
            sha256: sha256_hex(meta_bytes),
        },
    ];

    // 1. Failure after partial write on the first temp file leaves zero `.tmp` residue.
    let err1 = write_oauth_bundle_atomic_with(&root, "claude", "deadbeef-a1", &bundle, |file, bytes| {
        file.write_all(&bytes[..bytes.len() / 2])?;
        Err(std::io::Error::other("simulated partial write failure"))
    })
    .expect_err("partial write must fail");
    assert!(err1.to_string().contains("simulated partial write failure"), "{err1:#}");
    let slot_dir1 = root.join("claude/deadbeef-a1");
    let leftovers1: Vec<_> = fs::read_dir(&slot_dir1)
        .expect("slot dir1")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(leftovers1.is_empty(), "leftover files after failure 1: {leftovers1:?}");

    // 2. Failure during sync/write of second file also cleans up the first staged temp file.
    let mut call_idx = 0usize;
    let err2 = write_oauth_bundle_atomic_with(&root, "claude", "deadbeef-a2", &bundle, |file, bytes| {
        call_idx += 1;
        if call_idx == 1 {
            write_and_sync_file(file, bytes)
        } else {
            file.write_all(&bytes[..4])?;
            Err(std::io::Error::other("simulated sync failure on second file"))
        }
    })
    .expect_err("second file sync failure must fail");
    assert!(err2.to_string().contains("simulated sync failure"), "{err2:#}");
    let slot_dir2 = root.join("claude/deadbeef-a2");
    let leftovers2: Vec<_> = fs::read_dir(&slot_dir2)
        .expect("slot dir2")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(leftovers2.is_empty(), "leftover files after failure 2: {leftovers2:?}");

    let _ = fs::remove_dir_all(&root);
}
