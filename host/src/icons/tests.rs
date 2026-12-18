use super::*;
use crate::remote::identity::Identity;

fn hub() -> (Arc<Hub>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("codync-icons-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir.join("t.db")).unwrap();
    store
        .save_bot(&serde_json::from_value(json!({"id": "b1", "name": "b", "backend": "codex", "cwd": "/tmp"})).unwrap())
        .unwrap();
    let identity = Identity::load_or_create(&dir).unwrap();
    (Hub::new(store, "test".into(), identity, "token".into(), 0), dir)
}

#[tokio::test]
async fn cached_icons_and_color_changes_do_not_need_cloud_downloads() {
    let (hub, dir) = hub();
    let png = image::normalize(br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="#f00"/></svg>"##).unwrap();
    let icon = Icon { slot: 0, data_url: format!("data:image/png;base64,{}", STANDARD.encode(png)), tinted: false };
    commit(&hub, BTreeMap::from([("bot:b1".to_owned(), icon)])).unwrap();
    let before = list(&hub.store).unwrap()["bot:b1"].data_url.clone();
    let before_revision = snapshot(&hub.store).unwrap().icons_revision;
    let result = set(&hub, &json!({"target": "bot:b1", "tinted": true})).await.unwrap();
    assert_eq!(result["icons"]["bot:b1"]["dataUrl"], before);
    assert_eq!(result["icons"]["bot:b1"]["tinted"], true);
    assert!(result["iconsRevision"].as_i64().unwrap() > before_revision);
    // The cache survives reopening SQLite; there is no HTTP request on either read path.
    let reopened = Store::open(&dir.join("t.db")).unwrap();
    assert_eq!(list(&reopened).unwrap()["bot:b1"].data_url, before);
    assert_eq!(snapshot(&reopened).unwrap().icons_revision, result["iconsRevision"].as_i64().unwrap());
    let error = set(&hub, &json!({"target": "bot:b1", "data": STANDARD.encode(b"bad image")})).await;
    assert!(error.is_err());
    assert_eq!(list(&hub.store).unwrap()["bot:b1"].data_url, before);
    drop(reopened);
    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn concurrent_changes_and_unknown_targets_are_rejected_before_uploading() {
    let (hub, dir) = hub();
    assert!(set(&hub, &json!({"target": "bot:missing", "data": ""})).await.is_err());
    let agent = set(&hub, &json!({"target": "agent:claude", "remove": true})).await.unwrap_err();
    assert!(agent.to_string().contains("Only bots"));
    let guard = hub.store.icon_lock.lock().await;
    let error = set(&hub, &json!({"target": "bot:b1", "data": ""})).await.unwrap_err();
    assert!(error.to_string().contains("Another icon"));
    drop(guard);
    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn cleanup_clears_agent_and_deleted_bot_icons_but_keeps_live_bots() {
    let (hub, dir) = hub();
    let icon = |slot| Icon { slot, data_url: String::new(), tinted: false };
    let icons = BTreeMap::from([
        ("agent:claude".to_owned(), icon(0)),
        ("bot:b1".to_owned(), icon(1)),
        ("bot:gone".to_owned(), icon(2)),
    ]);
    assert_eq!(cleanup::stale(&hub.store, &icons).unwrap(), ["agent:claude", "bot:gone"]);
    // With cloud configured and unreachable, the agent icon leaves while the deleted bot's waits for its R2 delete.
    hub.store.kv_set("test_cloud_url", "http://127.0.0.1:9").expect("cloud url");
    commit(&hub, icons).unwrap();
    assert!(cleanup::sweep(&hub).await.is_err());
    assert_eq!(list(&hub.store).unwrap().keys().collect::<Vec<_>>(), ["bot:b1", "bot:gone"]);
    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

fn tiny_png() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    ::image::DynamicImage::new_rgba8(4, 4).write_to(&mut out, ::image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[tokio::test]
async fn user_and_group_avatars_persist_locally_without_cloud_and_reject_svg_or_html() {
    let (hub, dir) = hub();
    hub.store
        .save_bot(
            &serde_json::from_value(json!({"id": "g1", "name": "Squad", "kind": "group", "members": ["b1"]})).unwrap(),
        )
        .unwrap();

    // User avatar reads null initially, saves locally without cloud, and survives cleanup::stale.
    assert!(user_avatar(&hub.store).unwrap()["avatarImage"].is_null());
    let png_data_url = format!("data:image/png;base64,{}", STANDARD.encode(tiny_png()));
    let saved_user = set_user_avatar(&hub, &json!({"avatarImage": png_data_url})).await.unwrap();
    let user_url = saved_user["avatarImage"].as_str().expect("saved user avatar").to_owned();
    assert!(user_url.starts_with("data:image/png;base64,"));
    assert_eq!(user_avatar(&hub.store).unwrap()["avatarImage"], user_url);
    assert_eq!(cleanup::stale(&hub.store, &list(&hub.store).unwrap()).unwrap(), Vec::<String>::new());

    // Group custom avatar via setIcon works locally without cloud.
    let group_res = set(&hub, &json!({"target": "bot:g1", "data": STANDARD.encode(tiny_png())})).await.unwrap();
    let group_url = group_res["icons"]["bot:g1"]["dataUrl"].as_str().expect("group icon").to_owned();
    assert!(group_url.starts_with("data:image/png;base64,"));

    // SVG and HTML are strictly rejected on both setIcon and set_user_avatar.
    let svg_b64 = STANDARD.encode(br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#);
    let html_b64 = STANDARD.encode(b"<!DOCTYPE html><script>alert(1)</script>");
    assert!(set(&hub, &json!({"target": "bot:g1", "data": svg_b64})).await.is_err());
    assert!(set(&hub, &json!({"target": "user", "data": html_b64})).await.is_err());
    assert!(
        set_user_avatar(&hub, &json!({"avatarImage": format!("data:image/svg+xml;base64,{svg_b64}")})).await.is_err()
    );
    assert!(set_user_avatar(&hub, &json!({"avatarImage": format!("data:text/html;base64,{html_b64}")})).await.is_err());

    // Deleting the group makes its icon stale; clearing user avatar removes it cleanly.
    hub.store.delete_bot("g1").unwrap();
    assert_eq!(cleanup::stale(&hub.store, &list(&hub.store).unwrap()).unwrap(), vec!["bot:g1"]);
    let cleared = set_user_avatar(&hub, &json!({"remove": true})).await.unwrap();
    assert!(cleared["avatarImage"].is_null());
    assert!(user_avatar(&hub.store).unwrap()["avatarImage"].is_null());

    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn target_and_avatar_image_validation_rejects_path_traversal_and_unsafe_inputs() {
    let (hub, dir) = hub();
    let png = tiny_png();

    for bad_target in ["", "../user", "bot:../b1", "bot:a/b", "bot:a\\b", "bot:a\0b"] {
        assert!(
            apply_avatar_change(&hub, bad_target, AvatarChange::Set { png: png.clone() }).await.is_err(),
            "target {bad_target:?} should be rejected"
        );
        assert!(
            set(&hub, &json!({"target": bad_target, "data": STANDARD.encode(&png)})).await.is_err(),
            "setIcon target {bad_target:?} should be rejected"
        );
    }

    assert!(parse_avatar_image(&json!("../../../etc/passwd"), false).await.is_err());
    assert!(parse_avatar_image(&json!("not!valid!base64"), false).await.is_err());
    assert!(parse_avatar_image(&json!(123), false).await.is_err());
    assert!(parse_avatar_image(&json!(null), false).await.unwrap().is_none());
    assert!(matches!(parse_avatar_image(&json!(null), true).await.unwrap(), Some(AvatarChange::Remove)));
    assert!(matches!(parse_avatar_image(&json!("   "), false).await.unwrap(), Some(AvatarChange::Remove)));
    assert!(parse_avatar_image(&json!("data:image/png;charset=utf-8,"), false).await.is_err());

    let svg_b64 = STANDARD.encode(br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#);
    assert!(parse_avatar_image(&json!(svg_b64), false).await.is_err());
    assert!(parse_avatar_image(&json!(format!("data:image/png;base64,{svg_b64}")), false).await.is_err());

    let oversized = "A".repeat(image::MAX_INPUT.div_ceil(3) * 4 + 4);
    assert!(parse_avatar_image(&json!(oversized), false).await.is_err());

    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn cleanup_reclaims_deleted_bot_and_group_slots_locally_without_cloud() {
    let (hub, dir) = hub();
    assert!(!should_sync_cloud(&hub), "local mode has no cloud configured");
    hub.store
        .save_bot(
            &serde_json::from_value(json!({"id": "g1", "name": "Squad", "kind": "group", "members": ["b1"]}))
                .expect("group config"),
        )
        .expect("save group");
    hub.store
        .save_bot(
            &serde_json::from_value(json!({"id": "b2", "name": "b2", "backend": "codex", "cwd": "/tmp"}))
                .expect("b2 config"),
        )
        .expect("save b2");
    hub.store
        .save_bot(
            &serde_json::from_value(json!({"id": "b_gone", "name": "gone", "backend": "codex", "cwd": "/tmp"}))
                .expect("b_gone config"),
        )
        .expect("save b_gone");

    let icon = |slot| Icon { slot, data_url: String::new(), tinted: false };
    let mut icons = BTreeMap::from([
        (USER_TARGET.to_owned(), icon(0)),
        ("bot:b1".to_owned(), icon(1)),
        ("bot:g1".to_owned(), icon(2)),
        ("bot:b_gone".to_owned(), icon(3)),
    ]);
    for slot in 4..SLOTS {
        icons.insert(format!("bot:z_old_{slot:03}"), icon(slot));
    }
    commit(&hub, icons).expect("fill all 128 icon slots");

    let full_err = apply_avatar_change(&hub, "bot:b2", AvatarChange::Set { png: tiny_png() })
        .await
        .err()
        .expect("128th slot full");
    assert!(full_err.to_string().contains("128 custom icons"), "{full_err}");

    hub.store.delete_bot("g1").expect("delete group");
    hub.store.delete_bot("b_gone").expect("delete bot");

    cleanup::sweep(&hub).await.expect("local cleanup succeeds without cloud");

    let remaining = list(&hub.store).expect("list icons after sweep");
    assert!(remaining.contains_key(USER_TARGET));
    assert!(remaining.contains_key("bot:b1"));
    assert!(!remaining.contains_key("bot:g1"));
    assert!(!remaining.contains_key("bot:b_gone"));

    apply_avatar_change(&hub, "bot:b2", AvatarChange::Set { png: tiny_png() })
        .await
        .expect("reclaimed slot lets live bot save custom avatar");
    assert!(get_data_url(&hub.store, "bot:b2").expect("read b2 avatar").is_some());

    drop(hub);
    std::fs::remove_dir_all(dir).expect("cleanup dir");
}

#[tokio::test]
async fn decode_limiter_and_set_user_avatar_lock_prevent_concurrent_decodes_without_deadlock() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let (hub, dir) = hub();
    let png_b64 = STANDARD.encode(tiny_png());
    let png_data_url = format!("data:image/png;base64,{png_b64}");

    // Part A: set_user_avatar acquires icon_lock and rejects concurrent saves without self-deadlock.
    let guard = hub.store.icon_lock.lock().await;
    for payload in [json!({"avatarImage": png_data_url}), json!({"data": png_b64}), json!({"remove": true})] {
        let err = set_user_avatar(&hub, &payload).await.expect_err("concurrent save should fail while locked");
        assert!(err.to_string().contains("Another icon"), "{err}");
    }
    drop(guard);

    set_user_avatar(&hub, &json!({"avatarImage": png_data_url}))
        .await
        .expect("set_user_avatar succeeds without self-deadlock");

    // Part B: DECODE_SEMAPHORE gates parse_avatar_image when permits are exhausted.
    let held = Arc::clone(&DECODE_SEMAPHORE).acquire_owned().await.expect("acquire decode permit");
    let raw_for_task = json!(png_data_url);
    let mut handle = tokio::spawn(async move { parse_avatar_image(&raw_for_task, false).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut handle).await.is_err(),
        "parse_avatar_image should wait while decode semaphore permit is held"
    );
    drop(held);
    let parsed = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("decode completes once permit released")
        .expect("task join")
        .expect("valid png");
    assert!(matches!(parsed, Some(AvatarChange::Set { .. })));

    // Part C: concurrent decode tasks stay bounded to MAX_CONCURRENT_DECODES and join cleanly with set_user_avatar.
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let active = Arc::clone(&active);
        let max_active = Arc::clone(&max_active);
        tasks.push(tokio::spawn(run_decode_bounded(move || {
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_active.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(15));
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        })));
    }
    for task in tasks {
        task.await.expect("task join").expect("bounded decode");
    }
    assert!(max_active.load(Ordering::SeqCst) <= MAX_CONCURRENT_DECODES);

    let user_req = json!({"avatarImage": png_data_url});
    let parse_req = json!(png_data_url);
    let (user_res, parse_res) = tokio::join!(set_user_avatar(&hub, &user_req), parse_avatar_image(&parse_req, false));
    user_res.expect("concurrent set_user_avatar succeeds");
    assert!(matches!(parse_res.expect("concurrent parse_avatar_image succeeds"), Some(AvatarChange::Set { .. })));

    drop(hub);
    std::fs::remove_dir_all(dir).expect("cleanup dir");
}
