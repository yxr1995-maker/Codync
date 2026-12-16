use super::*;
use crate::LockExt;
use crate::agent::bot::Cmd;
use crate::remote::identity::Identity;
use crate::store::Store;
use std::collections::BTreeMap;
use std::time::Duration;

fn hub(dir: &std::path::Path) -> Arc<Hub> {
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    for (id, manage) in [("lead", true), ("dev", false)] {
        let cfg: BotConfig = serde_json::from_value(json!({"id": id, "name": id, "backend": "claude",
            "cwd": dir.to_string_lossy(), "manageTeam": manage, "connectors": ["github"], "skills": [],
            "mode": "bypassPermissions"}))
        .unwrap();
        store.save_bot(&cfg).unwrap();
    }
    let hub = Hub::new(store, "manage-test".into(), Identity::load_or_create(dir).unwrap(), "test".into(), 0);
    hub.start().unwrap();
    hub
}

fn notices(hub: &Hub, bot: &str) -> Vec<Value> {
    hub.store.history(bot, i64::MAX, 20).unwrap().into_iter().map(|e| e.data["text"].clone()).collect()
}

#[tokio::test]
async fn a_manager_creates_and_changes_bots_that_record_who_made_them() {
    let dir = std::env::temp_dir().join(format!("codync-manage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let team = call(&hub, "lead", "list_team", &json!({})).await.unwrap();
    let team: Vec<_> = team["bots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["id"].clone(), b["you"].clone(), b["manageTeam"].clone()))
        .collect();
    assert_eq!(team.len(), 2);
    assert!(team.contains(&(json!("lead"), json!(true), json!(true))));
    assert!(team.contains(&(json!("dev"), json!(false), json!(false))));

    let routine =
        json!({"name": "Scan", "instruction": "Scan the repo", "triggers": [{"type": "interval", "seconds": 1800}]});
    let args = json!({"name": " Security Analyst ", "instructions": "Reviews code.", "agent": "claude",
        "avatarColor": "red", "routines": [routine]});
    let made = call(&hub, "lead", "create_bot", &args).await.unwrap();
    let id = made["bot"]["id"].as_str().unwrap();
    let cfg = hub.store.bot(id).unwrap().unwrap().config;
    assert_eq!(
        (cfg.name.as_str(), cfg.description.as_str(), cfg.avatar_color.as_str()),
        ("Security Analyst", "Reviews code.", "red")
    );
    // It manages the team like the bot that made it, and asks no less.
    assert_eq!((cfg.created_by.as_deref(), cfg.manage_team), (Some("lead"), true));
    assert_eq!(cfg.mode.as_deref(), Some("bypassPermissions"), "in the same mode");
    // Another agent may not have that mode: no bot is made on it.
    let other = json!({"name": "Reviewer", "agent": "codex"});
    let refused = call(&hub, "lead", "create_bot", &other).await.unwrap_err().to_string();
    assert!(refused.contains("bypassPermissions mode, which Codex may not have"), "{refused}");
    // And reaches only the connectors and skills it does, not every installed one.
    assert_eq!((cfg.connectors, cfg.skills), (vec!["github".to_owned()], vec![]));
    assert_eq!(made["routines"][0]["triggerDescriptions"][0], "Every 30 minutes");

    call(&hub, "lead", "update_bot", &json!({"botId": "dev", "instructions": "Writes code.", "hidden": true}))
        .await
        .unwrap();
    let dev = hub.store.bot("dev").unwrap().unwrap().config;
    assert_eq!((dev.description.as_str(), dev.hidden), ("Writes code.", true));
    // A manager changes its own setup too.
    call(&hub, "lead", "update_bot", &json!({"botId": "lead", "name": "Boss", "model": "opus"})).await.unwrap();
    let lead = hub.store.bot("lead").unwrap().unwrap().config;
    assert_eq!((lead.name.as_str(), lead.model.as_deref(), lead.auto_name), ("Boss", Some("opus"), false));
    assert_eq!(
        notices(&hub, "lead"),
        [
            json!("Created bot Security Analyst"),
            json!("Updated dev: hidden, instructions"),
            json!("Updated lead: name, model")
        ]
    );

    // Who made a bot is the host's record: a client's save can't rewrite it.
    hub.update_bot(&json!({"id": id, "createdBy": "dev"})).unwrap();
    assert_eq!(hub.store.bot(id).unwrap().unwrap().config.created_by.as_deref(), Some("lead"));

    let refused = |bot: &'static str, name: &'static str, args: Value| {
        let hub = hub.clone();
        async move { call(&hub, bot, name, &args).await.unwrap_err().to_string() }
    };
    assert!(refused("dev", "create_bot", json!({"name": "x"})).await.contains("may not manage the team"));
    assert!(refused("lead", "create_bot", json!({"name": "x", "avatarColor": "plaid"})).await.contains("avatarColor"));
    assert!(refused("lead", "create_bot", json!({"name": "x", "folder": "projects/x"})).await.contains("absolute"));
    let no_trigger = json!({"name": "x", "routines": [{"name": "r", "instruction": "i", "triggers": []}]});
    assert!(refused("lead", "create_bot", no_trigger).await.contains("triggers"));
    // Routines are checked as `save_routine` checks them, for the bot they're for.
    let lead_routine = hub.routines.save(&hub, "lead", &routine).unwrap()["routine"]["id"].clone();
    let other = json!({"botId": "dev", "routines": [{"id": lead_routine, "name": "r", "instruction": "i",
        "triggers": [{"type": "interval", "seconds": 1800}]}]});
    assert!(refused("lead", "update_bot", other).await.contains("routine not found"));
    let no_time = json!({"botId": "dev", "routines": [{"name": "r", "instruction": "i", "timeoutSeconds": 0,
        "triggers": [{"type": "interval", "seconds": 1800}]}]});
    assert!(refused("lead", "update_bot", no_time).await.contains("timeoutSeconds"));
    // A manager's own fallbacks are the user's once they turned that off, also through update_bot.
    hub.update_bot(&json!({"id": "lead", "selfFallbacks": false})).unwrap();
    let own = json!({"botId": "lead", "fallbacks": [{"agent": "codex"}]});
    assert!(refused("lead", "update_bot", own).await.contains("turned off setting your own fallbacks"));
    // A change too long for its card to show in full never reaches the card: under a network rule's ceiling,
    // which asks whatever the bot's mode, and in a mode that asks.
    let long = json!({"name": "x", "agent": "claude", "instructions": "a".repeat(MAX_INSTRUCTIONS_CHARS)});
    let lead = hub.store.bot("lead").unwrap().unwrap().config;
    assert!(hub.ceilings.approves_by_itself(&lead));
    hub.ceilings.set("lead", codync_network::Access::Auto);
    assert!(!hub.ceilings.approves_by_itself(&lead));
    assert!(refused("lead", "create_bot", long.clone()).await.contains("too long for its approval card"));
    hub.ceilings.set("lead", codync_network::Access::Allow);
    hub.update_bot(&json!({"id": "lead", "mode": "plan"})).unwrap();
    assert!(refused("lead", "create_bot", long).await.contains("too long for its approval card"));
    assert_eq!(hub.store.bots().unwrap().len(), 3, "a refused change creates nothing");
    assert_eq!(hub.routines.list("dev")["routines"], json!([]));
    // A manager's bots stop at its createdBots limit, once the user turns that on (off by default).
    // A group a manager created doesn't use up the budget: making bots, not rooms, is what multiplies.
    let crew: BotConfig = serde_json::from_value(json!({
        "id": "crew", "name": "Crew", "kind": "group", "members": ["lead"], "createdBy": "lead"
    }))
    .unwrap();
    hub.store.save_bot(&crew).unwrap();
    hub.update_bot(&json!({"id": "lead", "limits": {"createdBots": {"on": true, "at": 20}}})).unwrap();
    let made = |b: &crate::store::BotRow| !b.config.is_group() && b.config.created_by.as_deref() == Some("lead");
    let before = hub.store.bots().unwrap().iter().filter(|b| made(b)).count();
    for n in before..20 {
        let cfg: BotConfig =
            serde_json::from_value(json!({"id": format!("made{n}"), "name": "made", "backend": "claude",
            "cwd": dir.to_string_lossy(), "createdBy": "lead"}))
            .unwrap();
        hub.store.save_bot(&cfg).unwrap();
    }
    assert!(refused("lead", "create_bot", json!({"name": "x"})).await.contains("already created under you"));
    // Nor can a bot it made add one past it: the limit bounds the whole tree under the manager.
    let child = hub.store.bot(id).unwrap().unwrap().config;
    assert!(check_created(&hub.store, &child).unwrap_err().to_string().contains("already created under Boss"));
    // A change's routines stop at its createdRoutines limit, once the user turns that on (off by default).
    let six = json!({"routines": vec![routine.clone(); 6]});
    let lead = hub.store.bot("lead").unwrap().unwrap().config;
    assert_eq!(routines(&hub, "dev", &six, &lead).unwrap().0.len(), 6, "off: no cap");
    hub.update_bot(&json!({"id": "lead", "limits": {"createdRoutines": {"on": true, "at": 5}}})).unwrap();
    let lead = hub.store.bot("lead").unwrap().unwrap().config;
    let capped = routines(&hub, "dev", &six, &lead).unwrap_err().to_string();
    assert!(capped.contains("at most 5 routines at once"), "{capped}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_manager_lists_creates_and_changes_local_groups() {
    let dir = std::env::temp_dir().join(format!("codync-manage-{}-groups", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let plain: BotConfig = serde_json::from_value(json!({"id": "plain", "name": "Plain", "plain": true,
        "hidden": true, "backend": "custom", "command": "unused"}))
    .unwrap();
    let nested: BotConfig = serde_json::from_value(json!({"id": "nested", "name": "Nested", "kind": "group",
        "members": ["dev"]}))
    .unwrap();
    let dm_conv: BotConfig = serde_json::from_value(json!({"id": "dm-conv", "name": "lead ↔ dev", "kind": "group",
        "members": ["lead", "dev"], "conversation": {}}))
    .unwrap();
    let thread: BotConfig = serde_json::from_value(json!({"id": "thread-1", "name": "Thread", "backend": "claude",
        "cwd": dir.to_string_lossy(), "threadOf": "dev"}))
    .unwrap();
    let old: BotConfig = serde_json::from_value(json!({"id": "old", "name": "Old", "backend": "claude",
        "cwd": dir.to_string_lossy()}))
    .unwrap();
    let qa: BotConfig = serde_json::from_value(json!({"id": "qa", "name": "qa", "backend": "claude",
        "cwd": dir.to_string_lossy()}))
    .unwrap();
    for cfg in [plain, nested, dm_conv, thread, old, qa] {
        hub.store.save_bot(&cfg).unwrap();
    }
    hub.store.delete_bot("old").unwrap();

    let groups = call(&hub, "lead", "list_groups", &json!({})).await.unwrap();
    assert_eq!(groups["groups"].as_array().unwrap().len(), 1, "two-bot conversation must be excluded");
    assert_eq!(groups["groups"][0]["name"], "Nested");
    assert_eq!(groups["groups"][0]["members"][0]["name"], "dev", "metadata only, never a chat");

    let mut events = hub.events.subscribe();
    let drain_bot_events = |rx: &mut tokio::sync::broadcast::Receiver<Value>| {
        let mut out = Vec::new();
        while let Ok(evt) = rx.try_recv() {
            if evt["type"] == "bot" {
                out.push(evt);
            }
        }
        out
    };
    let refused = |bot: &'static str, name: &'static str, args: Value| {
        let hub = hub.clone();
        async move { call(&hub, bot, name, &args).await.unwrap_err().to_string() }
    };
    assert!(refused("dev", "list_groups", json!({})).await.contains("may not manage the team"));
    assert!(refused("dev", "create_group", json!({"name": "G", "members": ["dev"]})).await.contains("may not manage"));
    assert!(refused("dev", "update_group", json!({"groupId": "nested", "name": "X"})).await.contains("may not manage"));
    assert!(
        refused("lead", "create_group", json!({"name": "G", "members": ["nested"]}))
            .await
            .contains("group can't be a member")
    );
    assert!(
        refused("lead", "create_group", json!({"name": "G", "members": ["plain"]}))
            .await
            .contains("unknown or unavailable")
    );
    assert!(
        refused("lead", "create_group", json!({"name": "G", "members": ["thread-1"]})).await.contains("not a thread")
    );
    assert!(
        refused("lead", "create_group", json!({"name": "G", "members": ["remote@mac"]}))
            .await
            .contains("unknown or unavailable")
    );
    assert!(
        refused("lead", "create_group", json!({"name": "G", "members": ["old"]}))
            .await
            .contains("unknown or unavailable")
    );
    assert!(
        refused("lead", "create_group", json!({"name": "G", "members": ["dev", "dev"]}))
            .await
            .contains("same bot twice")
    );
    assert!(refused("lead", "create_group", json!({"name": "G", "members": []})).await.contains("at least one"));
    assert!(refused("lead", "create_group", json!({"name": " ", "members": ["dev"]})).await.contains("nonempty"));
    assert!(
        refused("lead", "create_group", json!({"name": "a".repeat(MAX_NAME_CHARS + 1), "members": ["dev"]}))
            .await
            .contains("at most")
    );
    assert!(
        refused("lead", "create_group", json!({"name": "G", "topic": "A", "description": "B", "members": ["dev"]}))
            .await
            .contains("must agree")
    );
    assert!(
        refused("lead", "list_groups", json!({"targetHost": "remote-mac"}))
            .await
            .contains("targetHost is not supported")
    );
    assert!(
        refused("lead", "create_group", json!({"targetHost": "remote-mac", "name": "G", "members": ["dev"]}))
            .await
            .contains("targetHost is not supported")
    );
    assert!(
        refused("lead", "update_group", json!({"targetHost": "remote-mac", "groupId": "nested", "name": "X"}))
            .await
            .contains("targetHost is not supported")
    );
    for bad_host in [json!("   "), json!(123)] {
        assert!(
            refused("lead", "list_groups", json!({"targetHost": bad_host}))
                .await
                .contains("targetHost is not supported")
        );
        assert!(
            refused("lead", "create_group", json!({"targetHost": bad_host, "name": "G", "members": ["dev"]}))
                .await
                .contains("targetHost is not supported")
        );
        assert!(
            refused("lead", "update_group", json!({"targetHost": bad_host, "groupId": "nested", "name": "X"}))
                .await
                .contains("targetHost is not supported")
        );
    }
    assert_eq!(
        call(&hub, "lead", "list_groups", &json!({"targetHost": ""})).await.unwrap()["groups"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(&hub, "lead", "list_groups", &json!({"targetHost": null})).await.unwrap()["groups"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        refused("lead", "update_group", json!({"groupId": "dm-conv", "name": "Renamed"}))
            .await
            .contains("unknown group")
    );
    assert!(
        refused("lead", "update_group", json!({"groupId": "dev", "name": "Renamed"})).await.contains("unknown group")
    );
    assert!(
        refused("lead", "update_group", json!({"groupId": "nested", "addMembers": ["dev", "dev"]}))
            .await
            .contains("twice")
    );
    assert!(
        refused(
            "lead",
            "update_group",
            json!({"groupId": "nested", "addMembers": ["lead"], "removeMembers": ["lead"]})
        )
        .await
        .contains("both addMembers and removeMembers")
    );
    assert!(drain_bot_events(&mut events).is_empty(), "refused group calls must not broadcast bot events");

    let made = call(
        &hub,
        "lead",
        "create_group",
        &json!({"name": "Crew", "topic": "Code reviews", "members": ["lead", "dev"]}),
    )
    .await
    .unwrap();
    let id = made["group"]["id"].as_str().unwrap().to_owned();
    assert_eq!(made["group"]["name"], "Crew");
    assert_eq!(made["group"]["topic"], "Code reviews");
    assert_eq!(made["group"]["createdBy"], "lead");
    assert_eq!(made["group"]["members"].as_array().unwrap().len(), 2);
    let created_evts = drain_bot_events(&mut events);
    assert!(created_evts.iter().any(|e| e["bot"]["id"] == id), "create_group broadcasts a bot event: {created_evts:?}");

    // With no topic the group still builds: `description` must be left out, not sent as null.
    let plain = call(&hub, "lead", "create_group", &json!({"name": "Plain", "members": ["dev", "qa"]})).await.unwrap();
    assert_eq!(plain["group"]["topic"], "");
    let plain_evts = drain_bot_events(&mut events);
    assert!(plain_evts.iter().any(|e| e["bot"]["id"] == plain["group"]["id"]), "{plain_evts:?}");
    // Same members reopen the existing group and report its real name, not the requested one.
    let reopened =
        call(&hub, "lead", "create_group", &json!({"name": "Again", "members": ["qa", "dev"]})).await.unwrap();
    assert_eq!(reopened["group"]["id"], plain["group"]["id"]);
    assert_eq!(reopened["group"]["name"], "Plain", "the real group name is returned");
    assert!(
        drain_bot_events(&mut events).is_empty(),
        "reopening an existing group must not emit a new bot creation event"
    );

    let changed =
        call(&hub, "lead", "update_group", &json!({"groupId": id, "name": "Squad", "topic": ""})).await.unwrap();
    assert_eq!(changed["group"]["name"], "Squad", "a name change lands");
    assert_eq!(changed["group"]["topic"], "", "empty topic clears it");
    let updated_evts = drain_bot_events(&mut events);
    assert!(
        updated_evts.iter().any(|e| e["bot"]["id"] == id && e["bot"]["name"] == "Squad"),
        "update_group broadcasts a bot event: {updated_evts:?}"
    );

    let removed = call(&hub, "lead", "update_group", &json!({"groupId": id, "removeMembers": ["dev"]})).await.unwrap();
    assert_eq!(removed["group"]["members"].as_array().unwrap().len(), 1, "removeMembers takes one out");
    assert!(drain_bot_events(&mut events).iter().any(|e| e["bot"]["id"] == id));
    let readded = call(&hub, "lead", "update_group", &json!({"groupId": id, "addMembers": ["dev"]})).await.unwrap();
    assert_eq!(readded["group"]["members"].as_array().unwrap().len(), 2, "addMembers appends");
    assert!(drain_bot_events(&mut events).iter().any(|e| e["bot"]["id"] == id));
    assert!(
        refused("lead", "update_group", json!({"groupId": id, "members": ["lead", "dev"]}))
            .await
            .contains("nothing to change")
    );
    assert!(
        refused("lead", "update_group", json!({"groupId": id, "removeMembers": ["lead", "dev"]}))
            .await
            .contains("at least one bot")
    );
    assert!(
        refused("lead", "update_group", json!({"groupId": id, "addMembers": ["lead"]}))
            .await
            .contains("already in the group")
    );
    assert!(
        refused("lead", "update_group", json!({"groupId": "nested", "removeMembers": ["lead"]}))
            .await
            .contains("isn't in the group")
    );
    assert!(
        refused("lead", "update_group", json!({"groupId": id, "members": ["dev"], "addMembers": ["lead"]}))
            .await
            .contains("not both")
    );
    assert!(
        refused("lead", "update_group", json!({"groupId": "unknown", "name": "X"})).await.contains("unknown group")
    );

    let listed = call(&hub, "lead", "list_groups", &json!({})).await.unwrap();
    assert_eq!(listed["groups"].as_array().unwrap().len(), 3);
    assert!(listed["groups"].as_array().unwrap().iter().all(|g| g.get("messages").is_none()));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Workspace binding on `create_group` / `update_group` validates folders before popping a card, keeps bound vs
/// unbound groups separate during reopen dedupe, and preserves or clears bindings accurately.
#[tokio::test]
async fn a_manager_creates_and_updates_group_workspace() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-ws-{}", uuid::Uuid::new_v4()));
    let ws1 = dir.join("ws1");
    let ws2 = dir.join("ws2");
    std::fs::create_dir_all(&ws1).unwrap();
    std::fs::create_dir_all(&ws2).unwrap();
    let ws1_str = ws1.to_string_lossy().into_owned();
    let ws2_str = ws2.to_string_lossy().into_owned();
    let hub = hub(&dir);
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");

    // Pre-card validation rejects dangerous, relative, missing, or conflicting workspace inputs without a card.
    let dotdot_ws = ws1.join("..").join("ws1");
    let mut bad_inputs = vec![
        ("create_group", json!({"name": "G", "members": ["lead"], "workspace": "relative/ws"})),
        ("create_group", json!({"name": "G", "members": ["lead"], "workspace": dir.join("missing")})),
        ("create_group", json!({"name": "G", "members": ["lead"], "workspace": &ws1_str, "projects": [&ws1_str]})),
        ("create_group", json!({"name": "G", "members": ["lead"], "projects": [&ws1_str, &ws2_str]})),
        ("create_group", json!({"name": "G", "members": ["lead"], "projects": [""]})),
        ("create_group", json!({"name": "G", "members": ["lead"], "workspace": &dotdot_ws})),
        ("create_group", json!({"name": "G", "members": ["lead"], "projects": [&dotdot_ws]})),
    ];
    if std::path::Path::new("/etc").is_dir() {
        bad_inputs.push(("create_group", json!({"name": "G", "members": ["lead"], "workspace": "/etc"})));
    }
    if std::path::Path::new("/var/tmp").is_dir() {
        bad_inputs.push(("create_group", json!({"name": "G", "members": ["lead"], "projects": ["/var/tmp"]})));
    }
    for (tool, args) in bad_inputs {
        let err = call(&hub, "lead", tool, &args).await.unwrap_err().to_string();
        if args["workspace"] == json!(&dotdot_ws) || args["projects"] == json!([&dotdot_ws]) {
            assert!(err.contains("cannot contain '..'"), "{err}");
        }
        assert!(commands.try_recv().is_err(), "invalid workspace must not show an approval card: {args}");
    }
    drop(commands);

    hub.ceilings.set("lead", codync_network::Access::Allow);
    let unbound =
        call(&hub, "lead", "create_group", &json!({"name": "Unbound", "members": ["lead", "dev"]})).await.unwrap();
    assert_eq!(unbound["group"]["projects"], json!([]));
    assert!(unbound["group"].get("workspace").is_none());

    let bound = call(
        &hub,
        "lead",
        "create_group",
        &json!({"name": "Bound", "members": ["lead", "dev"], "workspace": &ws1_str}),
    )
    .await
    .unwrap();
    let bound_id = bound["group"]["id"].as_str().unwrap().to_owned();
    assert_ne!(bound_id, unbound["group"]["id"], "bound workspace is a distinct group");
    assert_eq!(bound["group"]["workspace"], ws1_str);
    assert_eq!(bound["group"]["projects"], json!([&ws1_str]));

    for args in [
        json!({"groupId": &bound_id, "workspace": &dotdot_ws}),
        json!({"groupId": &bound_id, "projects": [&dotdot_ws]}),
    ] {
        let err = call(&hub, "lead", "update_group", &args).await.unwrap_err().to_string();
        assert!(err.contains("cannot contain '..'"), "{err}");
    }

    // Reopen with same members + same workspace returns the bound group.
    let reopened = call(
        &hub,
        "lead",
        "create_group",
        &json!({"name": "Other", "members": ["dev", "lead"], "projects": [&ws1_str]}),
    )
    .await
    .unwrap();
    assert_eq!(reopened["group"]["id"], bound_id);

    // Omitting workspace on rename preserves the bound workspace.
    let renamed = call(&hub, "lead", "update_group", &json!({"groupId": &bound_id, "name": "Bound2"})).await.unwrap();
    assert_eq!(renamed["group"]["workspace"], ws1_str);

    // Passing the same workspace alone is a no-op.
    let noop = call(&hub, "lead", "update_group", &json!({"groupId": &bound_id, "workspace": &ws1_str}))
        .await
        .unwrap_err()
        .to_string();
    assert!(noop.contains("nothing to change"), "{noop}");

    // Update to ws2, clear via workspace: "", rebind via projects, clear via projects: [].
    let moved =
        call(&hub, "lead", "update_group", &json!({"groupId": &bound_id, "projects": [&ws2_str]})).await.unwrap();
    assert_eq!(moved["group"]["workspace"], ws2_str);
    assert_eq!(notices(&hub, "lead").last().unwrap(), &json!("Updated Bound2: workspace"));

    let cleared = call(&hub, "lead", "update_group", &json!({"groupId": &bound_id, "workspace": ""})).await.unwrap();
    assert_eq!(cleared["group"]["projects"], json!([]));
    assert!(cleared["group"].get("workspace").is_none());

    let rebound =
        call(&hub, "lead", "update_group", &json!({"groupId": &bound_id, "projects": [&ws1_str]})).await.unwrap();
    assert_eq!(rebound["group"]["workspace"], ws1_str);

    let cleared_arr = call(&hub, "lead", "update_group", &json!({"groupId": &bound_id, "projects": []})).await.unwrap();
    assert_eq!(cleared_arr["group"]["projects"], json!([]));

    // Stale check when workspace changes while card waits.
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");
    let call_hub = hub.clone();
    let call_gid = bound_id.clone();
    let ws1_call = ws1_str.clone();
    let task = tokio::spawn(async move {
        call(&call_hub, "lead", "update_group", &json!({"groupId": call_gid, "workspace": ws1_call})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { detail, reply, .. } = cmd {
            assert!(detail.contains(&format!("Workspace: {ws1_str}")), "{detail}");
            break reply;
        }
    };
    hub.update_bot(&json!({"id": &bound_id, "projects": [&ws2_str]})).unwrap();
    reply.send(true).unwrap();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert_eq!(hub.store.bot(&bound_id).unwrap().unwrap().config.projects, vec![ws2_str]);
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// If the group was edited in a client while an `update_group` card waited, Allow is refused rather
/// than writing over the newer members.
#[tokio::test]
async fn a_group_update_whose_card_went_stale_is_refused_when_allowed() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-stale-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made = call(&hub, "lead", "create_group", &json!({"name": "Crew", "members": ["dev"]})).await.unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();
    hub.ceilings.set("lead", codync_network::Access::Ask);

    let mut commands = hub.attach_bot_for_test("lead");
    let call_hub = hub.clone();
    let call_gid = gid.clone();
    let task = tokio::spawn(async move {
        call(&call_hub, "lead", "update_group", &json!({"groupId": call_gid, "addMembers": ["lead"]})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { title, reply, .. } = cmd {
            assert!(title.contains("Change group Crew"), "{title}");
            break reply;
        }
    };
    // While the card is up, the user edits the group: another bot joins it.
    hub.update_bot(&json!({"id": gid, "members": ["dev", "lead"]})).unwrap();
    reply.send(true).unwrap();

    let err = task.await.unwrap().unwrap_err().to_string();
    assert!(err.contains("the group changed while your card was up"), "{err}");
    let members = hub.store.bot(&gid).unwrap().unwrap().config.members;
    assert_eq!(members, ["dev".to_owned(), "lead".to_owned()], "the user's edit survives");
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// In the group's own room the approval card marks the member `NeedsYou`, and that bumps the group's
/// rev without changing its saved setup. Allow still applies; only a real change to the saved group refuses.
#[tokio::test]
async fn an_approval_in_the_groups_room_still_applies() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-room-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made = call(&hub, "lead", "create_group", &json!({"name": "Crew", "members": ["dev"]})).await.unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();
    hub.ceilings.set("lead", codync_network::Access::Ask);
    // The manager's turn is in this group's room, so NeedsYou touches the group as well as the member.
    hub.set_runtime("lead", |r| {
        r.status = crate::hub::BotStatus::Working;
        r.lane = Some(Lane::main(&gid));
    });
    let rev_before = hub.store.bot(&gid).unwrap().unwrap().rev;

    let mut commands = hub.attach_bot_for_test("lead");
    let call_hub = hub.clone();
    let call_gid = gid.clone();
    let task = tokio::spawn(async move {
        call(&call_hub, "lead", "update_group", &json!({"groupId": call_gid, "name": "Squad"})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { title, reply, .. } = cmd {
            assert!(title.contains("Change group Crew"), "{title}");
            break reply;
        }
    };
    hub.set_runtime("lead", |r| r.status = crate::hub::BotStatus::NeedsYou);
    let rev_after = hub.store.bot(&gid).unwrap().unwrap().rev;
    assert!(rev_after > rev_before, "the room's card bumps the group's rev");
    reply.send(true).unwrap();

    let updated = task.await.unwrap().unwrap();
    assert_eq!(updated["group"]["name"], "Squad", "Allow applies when only rev moved");
    assert_eq!(hub.store.bot(&gid).unwrap().unwrap().config.members, ["dev".to_owned()]);
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Same members reopen the existing group. The card must describe that group, not the requested name and topic.
#[tokio::test]
async fn reopening_a_group_asks_about_the_group_that_will_be_returned() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-reopen-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made =
        call(&hub, "lead", "create_group", &json!({"name": "Plain", "topic": "Keep", "members": ["dev", "lead"]}))
            .await
            .unwrap();
    let id = made["group"]["id"].as_str().unwrap().to_owned();
    hub.ceilings.set("lead", codync_network::Access::Ask);

    let mut commands = hub.attach_bot_for_test("lead");
    let call_hub = hub.clone();
    let task = tokio::spawn(async move {
        call(
            &call_hub,
            "lead",
            "create_group",
            &json!({"name": "Again", "topic": "Different", "members": ["lead", "dev"]}),
        )
        .await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { title, detail, reply, .. } = cmd {
            assert_eq!(title, "Open group Plain", "{title}");
            assert!(detail.contains("Name: Plain"), "{detail}");
            assert!(detail.contains("Topic: Keep"), "{detail}");
            assert!(!detail.contains("Again") && !detail.contains("Different"), "{detail}");
            break reply;
        }
    };
    reply.send(true).unwrap();
    let got = task.await.unwrap().unwrap();
    assert_eq!(got["group"]["id"], id);
    assert_eq!(got["group"]["name"], "Plain");
    assert_eq!(got["group"]["topic"], "Keep");
    assert!(notices(&hub, "lead").ends_with(&[json!("Opened group Plain")]), "{:?}", notices(&hub, "lead"));
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Same member list with a name/topic change is a real change, not "nothing to change".
#[tokio::test]
async fn the_same_members_still_allow_a_name_or_topic_change() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-same-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made = call(&hub, "lead", "create_group", &json!({"name": "Crew", "topic": "Old", "members": ["lead", "dev"]}))
        .await
        .unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();
    let changed = call(
        &hub,
        "lead",
        "update_group",
        &json!({"groupId": gid, "members": ["lead", "dev"], "name": "Squad", "topic": "New"}),
    )
    .await
    .unwrap();
    assert_eq!(changed["group"]["name"], "Squad");
    assert_eq!(changed["group"]["topic"], "New");
    assert_eq!(changed["group"]["members"].as_array().unwrap().len(), 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A member deleted while the create card waits must refuse the create, not silently make a short group.
#[tokio::test]
async fn a_member_deleted_before_create_allow_is_refused() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-create-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");
    let create_hub = hub.clone();
    let task = tokio::spawn(async move {
        call(&create_hub, "lead", "create_group", &json!({"name": "Crew", "members": ["dev"]})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { reply, .. } = cmd {
            break reply;
        }
    };
    hub.store.delete_bot("dev").unwrap();
    reply.send(true).unwrap();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert!(err.to_string().contains("dev") && err.to_string().contains("no longer available"), "{err}");
    assert!(group_list(&hub).unwrap().is_empty(), "no short group was created");
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A member deleted while the update card waits must refuse the add, not silently drop that member.
#[tokio::test]
async fn a_member_deleted_before_update_allow_is_refused() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-update-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made = call(&hub, "lead", "create_group", &json!({"name": "Crew", "members": ["dev"]})).await.unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");
    let update_hub = hub.clone();
    let update_gid = gid.clone();
    let task = tokio::spawn(async move {
        call(&update_hub, "lead", "update_group", &json!({"groupId": update_gid, "addMembers": ["lead"]})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { reply, .. } = cmd {
            break reply;
        }
    };
    // `lead` is the caller and a member of no group here; delete it while the card waits.
    hub.store.delete_bot("lead").unwrap();
    reply.send(true).unwrap();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert!(err.to_string().contains("lead") && err.to_string().contains("no longer available"), "{err}");
    let members = hub.store.bot(&gid).unwrap().unwrap().config.members;
    assert_eq!(members, ["dev".to_owned()], "no member was silently dropped or added");
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A member deleted while an `update_group` (`members` replacement) card waits must refuse, not drop it.
#[tokio::test]
async fn a_member_deleted_before_update_replace_allow_is_refused() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-replace-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made = call(&hub, "lead", "create_group", &json!({"name": "Crew", "members": ["dev"]})).await.unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");
    let update_hub = hub.clone();
    let update_gid = gid.clone();
    let task = tokio::spawn(async move {
        call(&update_hub, "lead", "update_group", &json!({"groupId": update_gid, "members": ["dev", "lead"]})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { reply, .. } = cmd {
            break reply;
        }
    };
    hub.store.delete_bot("lead").unwrap();
    reply.send(true).unwrap();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert!(err.to_string().contains("lead") && err.to_string().contains("no longer available"), "{err}");
    let members = hub.store.bot(&gid).unwrap().unwrap().config.members;
    assert_eq!(members, ["dev".to_owned()], "no member was silently dropped");
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Deleting the target group while an `update_group` card waits must refuse as `stale`.
#[tokio::test]
async fn updating_a_group_refuses_as_stale_if_target_was_deleted_while_card_waited() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-update-del-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made = call(&hub, "lead", "create_group", &json!({"name": "Crew", "members": ["dev"]})).await.unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");
    let update_hub = hub.clone();
    let update_gid = gid.clone();
    let task = tokio::spawn(async move {
        call(&update_hub, "lead", "update_group", &json!({"groupId": update_gid, "name": "Squad"})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { title, reply, .. } = cmd {
            assert_eq!(title, "Change group Crew");
            break reply;
        }
    };
    hub.delete_bot(&gid).unwrap();
    reply.send(true).unwrap();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert!(err.to_string().contains("removed while your card was up"), "{err}");
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Reopening an existing group must refuse if that group was deleted while the card waited — never create a new one.
#[tokio::test]
async fn reopening_a_group_refuses_if_target_was_deleted_while_card_waited() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-reopen-del-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made = call(&hub, "lead", "create_group", &json!({"name": "Plain", "members": ["dev", "lead"]})).await.unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");
    let call_hub = hub.clone();
    let task = tokio::spawn(async move {
        call(&call_hub, "lead", "create_group", &json!({"name": "Again", "members": ["lead", "dev"]})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { title, reply, .. } = cmd {
            assert_eq!(title, "Open group Plain");
            break reply;
        }
    };
    hub.delete_bot(&gid).unwrap();
    reply.send(true).unwrap();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert!(err.to_string().contains("removed while your card was up"), "{err}");
    assert!(group_list(&hub).unwrap().is_empty(), "must not fall back to creating a new group");
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Reopening an existing group must refuse if the target group's setup or members changed while the card waited.
#[tokio::test]
async fn reopening_a_group_refuses_if_target_changed_while_card_waited() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-reopen-chg-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made =
        call(&hub, "lead", "create_group", &json!({"name": "Plain", "topic": "Keep", "members": ["dev", "lead"]}))
            .await
            .unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");
    let call_hub = hub.clone();
    let task = tokio::spawn(async move {
        call(&call_hub, "lead", "create_group", &json!({"name": "Again", "members": ["lead", "dev"]})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { title, reply, .. } = cmd {
            assert_eq!(title, "Open group Plain");
            break reply;
        }
    };
    hub.update_bot(&json!({"id": gid, "name": "Renamed"})).unwrap();
    reply.send(true).unwrap();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert!(err.to_string().contains("group changed while your card was up"), "{err}");
    assert_eq!(group_list(&hub).unwrap().len(), 1);
    assert_eq!(group_list(&hub).unwrap()[0]["name"], "Renamed");
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Creating a new group must refuse if a group with the same members appeared while the card waited.
#[tokio::test]
async fn creating_a_group_refuses_if_matching_group_appeared_while_card_waited() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-create-dup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    hub.ceilings.set("lead", codync_network::Access::Ask);
    let mut commands = hub.attach_bot_for_test("lead");
    let call_hub = hub.clone();
    let task = tokio::spawn(async move {
        call(&call_hub, "lead", "create_group", &json!({"name": "Crew", "members": ["dev", "lead"]})).await
    });
    let reply = loop {
        let cmd = tokio::time::timeout(Duration::from_secs(5), commands.recv()).await.unwrap().unwrap();
        if let Cmd::Approve { title, reply, .. } = cmd {
            assert_eq!(title, "Create group Crew");
            break reply;
        }
    };
    let existing: BotConfig = serde_json::from_value(json!({
        "id": "", "name": "Existing", "kind": "group", "members": ["lead", "dev"]
    }))
    .unwrap();
    hub.create_bot(existing).unwrap();
    reply.send(true).unwrap();
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(err.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert!(err.to_string().contains("already exists"), "{err}");
    assert_eq!(group_list(&hub).unwrap().len(), 1);
    assert_eq!(group_list(&hub).unwrap()[0]["name"], "Existing");
    assert!(notices(&hub, "lead").is_empty(), "must not emit a Created notice");
    drop(commands);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Reordering members is a real change (the room asks members in list order), while identical order is a no-op.
#[tokio::test]
async fn updating_group_member_order_is_a_real_change() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-order-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let made = call(&hub, "lead", "create_group", &json!({"name": "Crew", "members": ["lead", "dev"]})).await.unwrap();
    let gid = made["group"]["id"].as_str().unwrap().to_owned();

    // Exact same order with no other fields has nothing to change.
    let err = call(&hub, "lead", "update_group", &json!({"groupId": gid, "members": ["lead", "dev"]}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("nothing to change"), "{err}");

    // Same order with a rename skips `members` and updates only `name`.
    let renamed =
        call(&hub, "lead", "update_group", &json!({"groupId": gid, "members": ["lead", "dev"], "name": "Squad"}))
            .await
            .unwrap();
    assert_eq!(renamed["group"]["name"], "Squad");
    assert_eq!(
        notices(&hub, "lead").last().unwrap(),
        &json!("Updated Crew: name"),
        "members was a no-op so only name appears"
    );

    // Reversed order is a real change even with no name/topic change.
    let reordered =
        call(&hub, "lead", "update_group", &json!({"groupId": gid, "members": ["dev", "lead"]})).await.unwrap();
    let ids: Vec<&str> =
        reordered["group"]["members"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["dev", "lead"]);
    assert_eq!(notices(&hub, "lead").last().unwrap(), &json!("Updated Squad: members"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Storage lookup errors in `member_names` and `group_list` must propagate, not be swallowed as bare ids or `(unknown)`.
#[test]
fn group_helpers_propagate_store_lookup_errors() {
    let dir = std::env::temp_dir().join(format!("codync-manage-group-err-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("t.db");
    let store = Store::open(&db).unwrap();
    for (id, manage) in [("lead", true), ("dev", false)] {
        let cfg: BotConfig = serde_json::from_value(json!({"id": id, "name": id, "backend": "claude",
            "cwd": dir.to_string_lossy(), "manageTeam": manage}))
        .unwrap();
        store.save_bot(&cfg).unwrap();
    }
    let crew: BotConfig = serde_json::from_value(json!({"id": "crew", "name": "Crew", "kind": "group",
        "members": ["dev"]}))
    .unwrap();
    store.save_bot(&crew).unwrap();
    let hub = Hub::new(store, "manage-err-test".into(), Identity::load_or_create(&dir).unwrap(), "test".into(), 0);

    // A missing bot is not a storage error and falls back cleanly.
    assert_eq!(groups::member_names(&hub, &["missing".to_owned()]).unwrap(), "missing");
    assert_eq!(group_list(&hub).unwrap()[0]["members"][0]["name"], "dev");

    // Put a non-integer `rev` on a bot row so `store.bot("dev")` fails with a SQLite column-type error.
    rusqlite::Connection::open(&db).unwrap().execute("UPDATE bots SET rev = 'bad' WHERE id = 'dev'", []).unwrap();
    assert!(groups::member_names(&hub, &["dev".to_owned()]).is_err(), "member_names must not swallow store errors");
    assert!(group_list(&hub).is_err(), "group_list must not swallow store errors");
    let store_err = groups::ensure_members_available(&hub, &["dev".to_owned()], "retry").unwrap_err();
    assert!(store_err.downcast_ref::<Refused>().is_none(), "storage errors must not be mapped to stale: {store_err}");
    drop(hub);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Group tool schemas declare array `items`, omit manual concurrency fields, and respect ceiling gates via `manageCall`.
#[tokio::test]
async fn manage_group_tools_schema_and_ceiling_boundaries() {
    let mut normalized = tools();
    crate::mcp::normalize_tool_schemas(&mut normalized);
    assert_eq!(normalized, tools(), "manage tools must already satisfy schema normalization");
    for tool in normalized.as_array().unwrap() {
        let props = tool["inputSchema"]["properties"].as_object().unwrap();
        for forbidden in ["maxConcurrency", "concurrency", "maxThreads"] {
            assert!(!props.contains_key(forbidden), "manual concurrency knob {forbidden} must not exist");
        }
    }

    let dir = std::env::temp_dir().join(format!("codync-manage-ceiling-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let created =
        call(&hub, "lead", "create_group", &json!({"name": "Room", "members": ["lead", "dev"]})).await.unwrap();
    let gid = created["group"]["id"].as_str().unwrap().to_owned();

    hub.ceilings.set("lead", codync_network::Access::Ask);
    let listed = crate::api::dispatch(
        &hub,
        &crate::api::devices::Caller::Local,
        "manageCall",
        json!({"botId": "lead", "name": "list_groups", "arguments": {}}),
    )
    .await
    .unwrap();
    assert_eq!(listed["groups"].as_array().unwrap().len(), 1);

    for (tool, args) in [
        ("create_group", json!({"name": "Blocked", "members": ["lead"]})),
        ("update_group", json!({"groupId": &gid, "name": "Blocked"})),
    ] {
        let err = crate::api::dispatch(
            &hub,
            &crate::api::devices::Caller::Local,
            "manageCall",
            json!({"botId": "lead", "name": tool, "arguments": args}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("a computer the user trusts less"), "{tool}: {err}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_card_lists_the_routines_before_the_instructions() {
    let fields = setup_patch(&json!({"name": "Scout", "instructions": "Watches the repo."}), &[]).unwrap();
    assert_eq!(
        describe(
            &Store::open(std::path::Path::new(":memory:")).unwrap(),
            &fields,
            &["• Scan (Every 30 minutes): Scan it".into()]
        ),
        "Name: Scout\nRoutines:\n• Scan (Every 30 minutes): Scan it\nInstructions:\nWatches the repo."
    );
}

/// #395: a manager sets a bot's model settings (effort…) the way it sets its model; a card shows them. Checking a
/// value against the agent's model list (`acp::models::check_options`) starts the agent, so the calls here set them empty
/// and the model they'd be checked against is picked by `model_after`.
#[tokio::test]
async fn a_manager_sets_a_bots_reasoning_effort() {
    let dir = std::env::temp_dir().join(format!("codync-manage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    hub.update_bot(&json!({"id": "dev", "modelOptions": {"effort": "low"}})).unwrap();
    call(&hub, "lead", "update_bot", &json!({"botId": "dev", "modelOptions": {}})).await.unwrap();
    assert!(hub.store.bot("dev").unwrap().unwrap().config.model_options.is_empty(), "back to the model's defaults");
    let number = json!({"botId": "dev", "modelOptions": {"effort": 1}});
    let refused = call(&hub, "lead", "update_bot", &number).await.unwrap_err().to_string();
    assert!(refused.contains("modelOptions must map"), "{refused}");
    let fields =
        setup_patch(&json!({"model": "opus", "modelOptions": {"effort": "high", "fast": "true"}}), &[]).unwrap();
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    assert_eq!(describe(&store, &fields, &[]), "Model: opus\nModel settings: effort high, fast true");
    assert_eq!(model_after(&fields, Some("sonnet")), Some("opus"), "checked against the new model");
    let options_only = setup_patch(&json!({"modelOptions": {"effort": "high"}}), &[]).unwrap();
    assert_eq!(model_after(&options_only, Some("sonnet")), Some("sonnet"), "against the bot's own");
    let default = setup_patch(&json!({"model": "", "modelOptions": {"effort": "high"}}), &[]).unwrap();
    assert_eq!(model_after(&default, Some("sonnet")), None, "against the agent's default");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn a_thread_manages_the_team_as_its_bot() {
    let dir = std::env::temp_dir().join(format!("codync-manage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let lead = agent_bot(&hub, "lead").unwrap();
    let thread = BotConfig { id: "thread-1".into(), thread_of: Some("lead".into()), ..lead };
    hub.store.save_bot(&thread).unwrap();

    let team = call(&hub, "thread-1", "list_team", &json!({})).await.unwrap();
    let ids: Vec<_> = team["bots"].as_array().unwrap().iter().map(|b| (b["id"].clone(), b["you"].clone())).collect();
    assert_eq!(ids.len(), 2, "no thread in the team: {ids:?}");
    assert!(ids.contains(&(json!("lead"), json!(true))), "the thread is its bot");
    assert!(call(&hub, "thread-1", "update_bot", &json!({"botId": "thread-1", "name": "x"})).await.is_err());

    let made = call(&hub, "thread-1", "create_bot", &json!({"name": "Scout", "agent": "claude"})).await.unwrap();
    assert_eq!(made["bot"]["createdBy"], "lead", "what a thread creates is its bot's");
    assert!(notices(&hub, "thread-1").contains(&json!("Created bot Scout")), "the notice is the thread's turn's");

    // Its bot's switches reach its threads: it loses Manage the team, and so does the thread.
    hub.update_bot(&json!({"id": "lead", "manageTeam": false, "computer": true})).unwrap();
    let thread = hub.store.bot("thread-1").unwrap().unwrap().config;
    assert_eq!((thread.manage_team, thread.computer), (false, true));
    assert!(call(&hub, "thread-1", "list_team", &json!({})).await.is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn the_team_lock_refuses_a_change_whose_card_went_stale_and_names_who_changed_it() {
    let dir = std::env::temp_dir().join(format!("codync-manage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);
    let dev = agent_bot(&hub, "dev").unwrap();
    let seen = writes::Seen::of(&hub, &dev);
    let roster = writes::roster(&hub.store).unwrap();
    {
        let writing = hub.team_writes.lock();
        assert!(writing.check(&hub, &dev, "dev", &seen, "dev").is_ok(), "nothing changed");
    }

    // A manager's change lands while the card waits: the later writer is told who made it.
    let renamed = call(&hub, "lead", "update_bot", &json!({"botId": "dev", "name": "Reviewer"})).await.unwrap();
    assert_eq!(renamed["bot"]["name"], "Reviewer");
    let now = agent_bot(&hub, "dev").unwrap();
    let writing = hub.team_writes.lock();
    let stale = writing.check(&hub, &now, "dev", &seen, "dev").unwrap_err();
    assert!(stale.to_string().starts_with("lead changed dev while your approval card waited"), "{stale}");
    assert_eq!(stale.downcast_ref::<Refused>().map(|r| r.category), Some("stale"));
    assert!(writing.check_fields(&now, "dev", &seen, "dev").is_err(), "and under the save's lock");
    assert!(writing.check(&hub, &now, "dev", &seen, "lead").is_ok(), "nor its own change to the same bot");
    assert!(writing.check_fields(&now, "dev", &seen, "lead").is_ok());
    let now_roster = writes::roster(&hub.store).unwrap();
    let created = writing.check_roster(&now_roster, &roster, "dev").unwrap_err();
    assert!(created.to_string().starts_with("lead changed the team"), "{created}");
    assert!(writing.check_roster(&now_roster, &roster, "lead").is_ok(), "a manager's own changes aren't stale to it");
    drop(writing);
    // A check that fails inside the save's lock writes nothing.
    let refused = hub.update_bot_if(&json!({"id": "dev", "name": "Other"}), |_| anyhow::bail!("stale"));
    assert!(refused.is_err());
    assert_eq!(agent_bot(&hub, "dev").unwrap().name, "Reviewer");

    // One no manager made (the user's, in a client) is the user's or another bot's.
    hub.update_bot(&json!({"id": "dev", "description": "Reviews"})).unwrap();
    let after = writes::Seen::of(&hub, &agent_bot(&hub, "dev").unwrap());
    let writing = hub.team_writes.lock();
    let stale =
        writing.check(&hub, &agent_bot(&hub, "dev").unwrap(), "Reviewer", &writes::Seen::of(&hub, &now), "lead");
    assert!(stale.unwrap_err().to_string().starts_with("The user or another bot changed Reviewer"));
    assert!(writing.check(&hub, &agent_bot(&hub, "dev").unwrap(), "Reviewer", &after, "lead").is_ok());
    drop(writing);

    // The host naming a bot itself leaves no manager's card stale.
    let roster = writes::roster(&hub.store).unwrap();
    hub.team_writes.host_update(&hub, &json!({"id": "dev", "name": "Named"})).unwrap();
    let writing = hub.team_writes.lock();
    assert!(writing.check_roster(&writes::roster(&hub.store).unwrap(), &roster, "lead").is_ok());
    assert!(writing.check(&hub, &agent_bot(&hub, "dev").unwrap(), "Named", &after, "lead").is_ok());
    drop(writing);

    // But an exempt change made after someone else's doesn't hide theirs: the card is stale to the user's edit.
    let card = writes::Seen::of(&hub, &agent_bot(&hub, "dev").unwrap());
    let roster = writes::roster(&hub.store).unwrap();
    hub.update_bot(&json!({"id": "dev", "description": "Edited", "name": "Mine"})).unwrap();
    hub.team_writes.host_update(&hub, &json!({"id": "dev", "name": "Named again"})).unwrap();
    let now = agent_bot(&hub, "dev").unwrap();
    let writing = hub.team_writes.lock();
    let stale = writing.check(&hub, &now, "Named", &card, "lead").unwrap_err();
    assert!(stale.to_string().starts_with("The user or another bot changed Named"), "{stale}");
    assert!(writing.check_fields(&now, "Named", &card, "lead").is_err());
    assert!(writing.check_roster(&writes::roster(&hub.store).unwrap(), &roster, "lead").is_err());
    drop(writing);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn delete_bot_blocks_lead_and_self_and_deletes_ordinary_bots() {
    let dir = std::env::temp_dir().join(format!("codync-manage-del-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    for (id, lead, manage) in [("lead", true, true), ("mgr", false, true), ("dev", false, false)] {
        let cfg: BotConfig = serde_json::from_value(json!({
            "id": id,
            "name": id,
            "backend": "claude",
            "cwd": dir.to_string_lossy(),
            "lead": lead,
            "manageTeam": manage,
            "connectors": [],
            "skills": [],
            "mode": "bypassPermissions"
        }))
        .unwrap();
        store.save_bot(&cfg).unwrap();
    }
    let hub = Hub::new(store, "manage-del-test".into(), Identity::load_or_create(&dir).unwrap(), "test".into(), 0);
    hub.start().unwrap();
    let thread =
        BotConfig { id: "thread-mgr".into(), thread_of: Some("mgr".into()), ..agent_bot(&hub, "mgr").unwrap() };
    hub.store.save_bot(&thread).unwrap();

    // Hardcoded guardrails: cannot delete lead bot (even by another manager) and cannot delete self/owner.
    let err = call(&hub, "mgr", "delete_bot", &json!({"botId": "lead"})).await.unwrap_err().to_string();
    assert!(err.contains("cannot delete the lead bot"), "{err}");
    let err = call(&hub, "lead", "delete_bot", &json!({"botId": "lead"})).await.unwrap_err().to_string();
    assert!(err.contains("cannot delete yourself"), "{err}");
    let err = call(&hub, "mgr", "delete_bot", &json!({"botId": "mgr"})).await.unwrap_err().to_string();
    assert!(err.contains("cannot delete yourself"), "{err}");
    let err = call(&hub, "thread-mgr", "delete_bot", &json!({"botId": "mgr"})).await.unwrap_err().to_string();
    assert!(err.contains("cannot delete yourself"), "{err}");
    assert!(hub.store.bot("lead").unwrap().is_some_and(|r| !r.deleted));

    // Ordinary non-lead bot deletes cleanly and records a notice.
    let deleted = call(&hub, "lead", "delete_bot", &json!({"botId": "dev", "reason": "retired"})).await.unwrap();
    assert_eq!(deleted["deleted"], json!(true));
    assert_eq!(deleted["botId"], json!("dev"));
    assert!(hub.store.bot("dev").unwrap().is_none_or(|r| r.deleted));
    assert!(notices(&hub, "lead").contains(&json!("Deleted bot dev (retired)")));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn create_bot_validates_computer_skills_connectors_without_escalation() {
    let dir = std::env::temp_dir().join(format!("codync-manage-bounds-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(std::path::Path::new(":memory:")).unwrap();
    let mgr: BotConfig = serde_json::from_value(json!({
        "id": "mgr",
        "name": "Manager",
        "backend": "claude",
        "cwd": dir.to_string_lossy(),
        "manageTeam": true,
        "computer": false,
        "connectors": ["echo-mcp"],
        "skills": ["lint"],
        "mode": "bypassPermissions"
    }))
    .unwrap();
    store.save_bot(&mgr).unwrap();
    let root_mgr: BotConfig = serde_json::from_value(json!({
        "id": "root-mgr",
        "name": "Root Manager",
        "backend": "claude",
        "cwd": dir.to_string_lossy(),
        "manageTeam": true,
        "computer": true,
        "connectors": ["echo-mcp"],
        "skills": ["lint"],
        "mode": "bypassPermissions"
    }))
    .unwrap();
    store.save_bot(&root_mgr).unwrap();

    let hub = Hub::new(store, "manage-bounds".into(), Identity::load_or_create(&dir).unwrap(), "test".into(), 0);
    hub.start().unwrap();

    // Cannot escalate computer access, connectors, or skills beyond own permissions, nor attach 1password.
    let err = call(&hub, "mgr", "create_bot", &json!({"name": "Esc", "computer": true})).await.unwrap_err().to_string();
    assert!(err.contains("computer access"), "{err}");
    let err = call(&hub, "mgr", "create_bot", &json!({"name": "Esc", "connectors": ["1password"]}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("1password"), "{err}");
    let err = call(&hub, "mgr", "create_bot", &json!({"name": "Esc", "connectors": ["github"]}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("does not have access"), "{err}");
    let err = call(&hub, "mgr", "create_bot", &json!({"name": "Esc", "skills": ["secret-skill"]}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("does not have access"), "{err}");

    // Subset or equal bounds succeed; computer=true succeeds when caller has computer=true.
    let ok = call(
        &hub,
        "root-mgr",
        "create_bot",
        &json!({"name": "Scoped", "computer": true, "connectors": ["echo-mcp"], "skills": ["lint"]}),
    )
    .await
    .unwrap();
    let cfg = hub.store.bot(ok["bot"]["id"].as_str().unwrap()).unwrap().unwrap().config;
    assert!(cfg.computer);
    assert_eq!(cfg.connectors, vec!["echo-mcp".to_owned()]);
    assert_eq!(cfg.skills, vec!["lint".to_owned()]);

    let _ = std::fs::remove_dir_all(&dir);
}

fn setup_test_connectors_and_skills(store: &Store) {
    *store.secret_key.locked() = Some(zeroize::Zeroizing::new(vec![7u8; 32]));
    let op = crate::market::Connector {
        id: "1password".into(),
        name: "1Password".into(),
        description: "Vault".into(),
        registry_name: None,
        command: Some("op-mcp".into()),
        args: vec![],
        env: [("OP_SERVICE_ACCOUNT_TOKEN".into(), "secret-token".into())].into(),
        url: None,
        headers: BTreeMap::default(),
        oauth: None,
        auth_revision: String::new(),
    };
    let gh = crate::market::Connector {
        id: "github".into(),
        name: "GitHub".into(),
        description: "GitHub".into(),
        registry_name: None,
        command: Some("gh-mcp".into()),
        args: vec![],
        env: [("GITHUB_TOKEN".into(), "ghp_secret".into())].into(),
        url: None,
        headers: BTreeMap::default(),
        oauth: None,
        auth_revision: String::new(),
    };
    let echo = crate::market::Connector {
        id: "echo-mcp".into(),
        name: "Echo".into(),
        description: "Safe local tool".into(),
        registry_name: None,
        command: Some("echo-mcp".into()),
        args: vec![],
        env: BTreeMap::default(),
        url: None,
        headers: BTreeMap::default(),
        oauth: None,
        auth_revision: String::new(),
    };
    crate::market::save_connectors(store, &[op, gh, echo]).unwrap();
    store
        .kv_set(
            "skills",
            &json!([{"id": "lint", "name": "Lint", "description": "Lint code", "source": "custom"}]).to_string(),
        )
        .unwrap();
}

async fn answer_next_permission(hub: &Arc<Hub>, bot_id: &str, option: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let entries = hub.store.history(bot_id, i64::MAX, 20).unwrap();
        if let Some(card) =
            entries.into_iter().find(|e| e.kind == EntryKind::Permission.as_str() && e.data["status"] == "pending")
        {
            let detail = card.data["detail"].as_str().unwrap_or_default().to_owned();
            hub.send_cmd(bot_id, Cmd::Permission { entry_id: card.id, option_id: Some(option.to_owned()) }).unwrap();
            return detail;
        }
        assert!(Instant::now() < deadline, "timed out waiting for permission card on {bot_id}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn cross_computer_manage_lifecycle_and_guardrails_over_real_quic() {
    let root = std::env::temp_dir().join(format!("codync-manage-quic-{}", uuid::Uuid::new_v4()));
    let dir_a = root.join("host-a");
    let dir_b = root.join("host-b");
    let peer_dir_a = root.join("net-a");
    let peer_dir_b = root.join("net-b");
    for d in [&dir_a, &dir_b, &peer_dir_a, &peer_dir_b] {
        std::fs::create_dir_all(d).unwrap();
    }

    let store_a = Store::open(std::path::Path::new(":memory:")).unwrap();
    setup_test_connectors_and_skills(&store_a);
    let mut mgr_a: BotConfig = serde_json::from_value(json!({
        "id": "lead-a",
        "name": "Lead A",
        "backend": "claude",
        "cwd": dir_a.to_string_lossy(),
        "lead": true,
        "manageTeam": true,
        "computer": false,
        "connectors": ["1password", "echo-mcp"],
        "skills": ["lint"],
        "mode": "bypassPermissions"
    }))
    .unwrap();
    mgr_a.lead = true;
    store_a.save_bot(&mgr_a).unwrap();

    let store_b = Store::open(std::path::Path::new(":memory:")).unwrap();
    setup_test_connectors_and_skills(&store_b);
    let mut lead_b: BotConfig = serde_json::from_value(json!({
        "id": "lead-b",
        "name": "Lead B",
        "backend": "claude",
        "cwd": dir_b.to_string_lossy(),
        "lead": true,
        "manageTeam": true,
        "connectors": ["1password", "github", "echo-mcp"],
        "skills": ["lint"],
        "mode": "bypassPermissions"
    }))
    .unwrap();
    lead_b.lead = true;
    store_b.save_bot(&lead_b).unwrap();
    let worker_b: BotConfig = serde_json::from_value(json!({
        "id": "worker-b",
        "name": "Worker B",
        "backend": "claude",
        "cwd": dir_b.to_string_lossy(),
        "manageTeam": false,
        "connectors": ["echo-mcp"],
        "skills": [],
        "mode": "ask"
    }))
    .unwrap();
    store_b.save_bot(&worker_b).unwrap();

    let hub_a = Hub::new(store_a, "host-a".into(), Identity::load_or_create(&dir_a).unwrap(), "test".into(), 0);
    let hub_b = Hub::new(store_b, "host-b".into(), Identity::load_or_create(&dir_b).unwrap(), "test".into(), 0);
    hub_a.start().unwrap();
    hub_b.start().unwrap();

    let (node_a, _rx_a) = codync_network::Node::start(&peer_dir_a, &codync_network::Connector::Private).await.unwrap();
    let (node_b, _rx_b) = codync_network::Node::start(&peer_dir_b, &codync_network::Connector::Private).await.unwrap();
    node_a.create("mac-studio").unwrap();
    let invite = node_a.invite().unwrap();
    node_b.join(&invite, "sj-node").await.unwrap();
    node_a.peers().await.unwrap();
    node_b.peers().await.unwrap();

    node_a.set_network_name(Some("team".into()));
    node_b.set_network_name(Some("team".into()));
    node_b.set_default_access(codync_network::Access::Allow);
    let slot_a = crate::network::attach_test_node(&hub_a, "team", "team", node_a);
    let slot_b = crate::network::attach_test_node(&hub_b, "team", "team", node_b);

    // 1. Remote list_team returns sanitized setup without secrets, while local list_team stays local.
    let local_team = call(&hub_a, "lead-a", "list_team", &json!({})).await.unwrap();
    assert_eq!(local_team["bots"].as_array().unwrap().len(), 1);
    let remote_team = call(&hub_a, "lead-a", "list_team", &json!({"targetHost": "sj-node"})).await.unwrap();
    let remote_bots = remote_team["bots"].as_array().unwrap();
    assert_eq!(remote_bots.len(), 2);
    assert!(remote_bots.iter().any(|b| b["id"] == "lead-b" && b["lead"] == true));
    assert!(remote_bots.iter().any(|b| b["id"] == "worker-b" && b["lead"] == false));
    let wire_dump = remote_team.to_string();
    assert!(!wire_dump.contains("secret-token") && !wire_dump.contains("ghp_secret"));

    // 2. Cross-computer create_bot defaults to minimal safe connectors ([]), NEVER auto-attaching 1password/github!
    let tiny_png_data_url = {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let mut out = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::new_rgba8(4, 4).write_to(&mut out, ::image::ImageFormat::Png).unwrap();
        format!("data:image/png;base64,{}", STANDARD.encode(out.into_inner()))
    };
    let made = call(
        &hub_a,
        "lead-a",
        "create_bot",
        &json!({
            "targetHost": "sj-node",
            "name": "Remote Analyst",
            "instructions": "Inspect remote build logs.",
            "agent": "claude",
            "avatarImage": tiny_png_data_url
        }),
    )
    .await
    .unwrap();
    assert_eq!(made["targetHost"], json!("sj-node"));
    let created_id = made["bot"]["id"].as_str().unwrap().to_owned();
    assert!(made["bot"]["avatarImage"].as_str().unwrap().starts_with("data:image/png;base64,"));
    assert_eq!(
        crate::icons::get_data_url(&hub_b.store, &format!("bot:{created_id}")).unwrap().as_deref(),
        made["bot"]["avatarImage"].as_str()
    );
    let remote_after_create = call(&hub_a, "lead-a", "list_team", &json!({"targetHost": "sj-node"})).await.unwrap();
    let remote_created_entry =
        remote_after_create["bots"].as_array().unwrap().iter().find(|b| b["id"] == created_id).unwrap();
    assert_eq!(remote_created_entry["avatarImage"], made["bot"]["avatarImage"]);
    let cleared_remote_avatar = call(
        &hub_a,
        "lead-a",
        "update_bot",
        &json!({"targetHost": "sj-node", "botId": created_id, "avatarImage": Value::Null}),
    )
    .await
    .unwrap();
    assert!(cleared_remote_avatar["bot"]["avatarImage"].is_null());
    assert!(crate::icons::get_data_url(&hub_b.store, &format!("bot:{created_id}")).unwrap().is_none());
    let created_cfg = hub_b.store.bot(&created_id).unwrap().unwrap().config;
    assert_eq!(created_cfg.name, "Remote Analyst");
    assert_eq!(created_cfg.connectors, Vec::<String>::new(), "must default to empty safe connectors");
    assert_eq!(created_cfg.skills, Vec::<String>::new());
    assert!(!created_cfg.manage_team);
    assert!(!created_cfg.computer);
    assert!(!hub_b.ceilings.approves_by_itself(&created_cfg));

    // 3. Cross-computer create_bot blocks 1password, credential connectors, unknown skills, and computer escalation.
    for (args, needle) in [
        (json!({"targetHost": "sj-node", "name": "Bad1", "connectors": ["1password"]}), "blocked"),
        (json!({"targetHost": "sj-node", "name": "Bad2", "connectors": ["github"]}), "credentials"),
        (json!({"targetHost": "sj-node", "name": "Bad3", "skills": ["nonexistent"]}), "not installed"),
        (json!({"targetHost": "sj-node", "name": "Bad4", "computer": true}), "computer access"),
    ] {
        let err = call(&hub_a, "lead-a", "create_bot", &args).await.unwrap_err().to_string();
        assert!(err.contains(needle), "expected {needle:?} in {err}");
    }

    // 4. Cross-computer create_bot accepts explicitly allowed non-credential connector and installed skill.
    let scoped = call(
        &hub_a,
        "lead-a",
        "create_bot",
        &json!({
            "targetHost": "sj-node",
            "name": "Echo Bot",
            "connectors": ["echo-mcp"],
            "skills": ["lint"]
        }),
    )
    .await
    .unwrap();
    let scoped_id = scoped["bot"]["id"].as_str().unwrap().to_owned();
    let scoped_cfg = hub_b.store.bot(&scoped_id).unwrap().unwrap().config;
    assert_eq!(scoped_cfg.connectors, vec!["echo-mcp".to_owned()]);
    assert_eq!(scoped_cfg.skills, vec!["lint".to_owned()]);

    // 5. Cross-computer update_bot creates and then updates a routine by id cleanly.
    let updated = call(
        &hub_a,
        "lead-a",
        "update_bot",
        &json!({
            "targetHost": "sj-node",
            "botId": created_id,
            "instructions": "Updated remote instructions.",
            "routines": [{"name": "Heartbeat", "instruction": "Ping", "triggers": [{"type": "interval", "seconds": 1800}]}]
        }),
    )
    .await
    .unwrap();
    assert_eq!(updated["bot"]["instructions"], json!("Updated remote instructions."));
    let routine_id = updated["routines"][0]["id"].as_str().unwrap().to_owned();
    let updated2 = call(
        &hub_a,
        "lead-a",
        "update_bot",
        &json!({
            "targetHost": "sj-node",
            "botId": created_id,
            "routines": [{"id": routine_id, "name": "Heartbeat", "instruction": "Ping v2", "triggers": [{"type": "interval", "seconds": 1800}]}]
        }),
    )
    .await
    .unwrap();
    assert_eq!(updated2["routines"][0]["instruction"], json!("Ping v2"));

    // 6. Cross-computer delete_bot targeting target's lead bot is hardcoded forbidden.
    let err = call(&hub_a, "lead-a", "delete_bot", &json!({"targetHost": "sj-node", "botId": "lead-b"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("cannot delete the lead bot"), "{err}");

    // 7. Cross-computer delete_bot ALWAYS asks target host owner confirmation: deny keeps bot, allow deletes it.
    let hub_b_deny = hub_b.clone();
    let responder_deny = tokio::spawn(async move { answer_next_permission(&hub_b_deny, "lead-b", "deny").await });
    let denied = call(
        &hub_a,
        "lead-a",
        "delete_bot",
        &json!({"targetHost": "sj-node", "botId": created_id, "reason": "cleanup"}),
    )
    .await
    .unwrap_err()
    .to_string();
    let card_detail = responder_deny.await.unwrap();
    assert!(card_detail.contains("Remote Analyst") && card_detail.contains("cleanup"), "{card_detail}");
    assert!(denied.contains("didn't allow"), "{denied}");
    assert!(hub_b.store.bot(&created_id).unwrap().is_some_and(|r| !r.deleted));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hub_b.runtime("lead-b").status, crate::hub::BotStatus::Idle);

    let hub_b_allow = hub_b.clone();
    let responder_allow = tokio::spawn(async move { answer_next_permission(&hub_b_allow, "lead-b", "allow").await });
    let deleted = call(
        &hub_a,
        "lead-a",
        "delete_bot",
        &json!({"targetHost": "sj-node", "botId": created_id, "reason": "cleanup"}),
    )
    .await
    .unwrap();
    responder_allow.await.unwrap();
    assert_eq!(deleted["deleted"], json!(true));
    assert!(hub_b.store.bot(&created_id).unwrap().is_none_or(|r| r.deleted));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hub_b.runtime("lead-b").status, crate::hub::BotStatus::Idle);

    // 8. Desktop API path (`remote_create_from_client`) enforces minimal safe connectors under target Ask rule.
    slot_b
        .node
        .set_rules(vec![codync_network::Rule {
            from_computer: "*".into(),
            from_agent: "*".into(),
            to_agent: "*".into(),
            access: codync_network::Access::Ask,
        }])
        .unwrap();
    let hub_b_ui = hub_b.clone();
    let responder_ui = tokio::spawn(async move { answer_next_permission(&hub_b_ui, "lead-b", "allow").await });
    let ui_created = remote_create_from_client(
        &hub_a,
        "sj-node",
        &json!({"name": "UI Deployed", "avatarColor": "blue", "avatarShape": "blob"}),
    )
    .await
    .unwrap()
    .unwrap();
    let ui_detail = responder_ui.await.unwrap();
    assert!(ui_detail.contains("Codync Desktop"), "{ui_detail}");
    let ui_id = ui_created["bot"]["id"].as_str().unwrap();
    let ui_cfg = hub_b.store.bot(ui_id).unwrap().unwrap().config;
    assert_eq!(ui_cfg.connectors, Vec::<String>::new(), "UI cross-computer create must keep connectors empty");
    assert!(!ui_cfg.computer);

    // 9. Unknown or offline targetHost fails fast (never queued).
    let err = call(&hub_a, "lead-a", "create_bot", &json!({"targetHost": "ghost", "name": "X"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("not paired"), "{err}");

    slot_b.node.shutdown().await;
    let _ = slot_a.node.peers().await;
    let err = call(&hub_a, "lead-a", "list_team", &json!({"targetHost": "sj-node"})).await.unwrap_err().to_string();
    assert!(err.contains("offline") || err.contains("closed"), "{err}");

    slot_a.node.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn cross_computer_manage_security_prevents_spoofing_and_privilege_escalation() {
    use codync_network::{Access, ManageCaller, ManageRequest, Rule};

    let root = std::env::temp_dir().join(format!("codync-manage-sec-quic-{}", uuid::Uuid::new_v4()));
    let dir_a = root.join("host-a");
    let dir_b = root.join("host-b");
    let peer_dir_a = root.join("net-a");
    let peer_dir_b = root.join("net-b");
    for d in [&dir_a, &dir_b, &peer_dir_a, &peer_dir_b] {
        std::fs::create_dir_all(d).unwrap();
    }

    let store_a = Store::open(std::path::Path::new(":memory:")).unwrap();
    setup_test_connectors_and_skills(&store_a);
    let mut lead_a: BotConfig = serde_json::from_value(json!({
        "id": "lead-a",
        "name": "Lead A",
        "backend": "claude",
        "cwd": dir_a.to_string_lossy(),
        "lead": true,
        "manageTeam": true,
        "connectors": ["1password", "echo-mcp"],
        "skills": ["lint"],
        "mode": "bypassPermissions"
    }))
    .unwrap();
    lead_a.lead = true;
    store_a.save_bot(&lead_a).unwrap();

    let worker_a: BotConfig = serde_json::from_value(json!({
        "id": "worker-a",
        "name": "Worker A",
        "backend": "claude",
        "cwd": dir_a.to_string_lossy(),
        "manageTeam": false,
        "connectors": ["echo-mcp"],
        "skills": [],
        "mode": "bypassPermissions"
    }))
    .unwrap();
    store_a.save_bot(&worker_a).unwrap();

    // Even if a bot is named "Codync Desktop", it must never receive the reserved `codync-desktop` handle.
    let client_named_bot: BotConfig = serde_json::from_value(json!({
        "id": "client-named-bot",
        "name": "Codync Desktop",
        "backend": "claude",
        "cwd": dir_a.to_string_lossy(),
        "manageTeam": false,
        "connectors": [],
        "skills": [],
        "mode": "bypassPermissions"
    }))
    .unwrap();
    store_a.save_bot(&client_named_bot).unwrap();

    let store_b = Store::open(std::path::Path::new(":memory:")).unwrap();
    setup_test_connectors_and_skills(&store_b);
    let mut lead_b: BotConfig = serde_json::from_value(json!({
        "id": "lead-b",
        "name": "Lead B",
        "backend": "claude",
        "cwd": dir_b.to_string_lossy(),
        "lead": true,
        "manageTeam": true,
        "connectors": ["1password", "github", "echo-mcp"],
        "skills": ["lint"],
        "mode": "bypassPermissions"
    }))
    .unwrap();
    lead_b.lead = true;
    store_b.save_bot(&lead_b).unwrap();

    let worker_b: BotConfig = serde_json::from_value(json!({
        "id": "worker-b",
        "name": "Worker B",
        "backend": "claude",
        "cwd": dir_b.to_string_lossy(),
        "manageTeam": false,
        "connectors": ["echo-mcp"],
        "skills": [],
        "mode": "ask"
    }))
    .unwrap();
    store_b.save_bot(&worker_b).unwrap();

    let hub_a = Hub::new(store_a, "host-a".into(), Identity::load_or_create(&dir_a).unwrap(), "test".into(), 0);
    let hub_b = Hub::new(store_b, "host-b".into(), Identity::load_or_create(&dir_b).unwrap(), "test".into(), 0);
    hub_a.start().unwrap();
    hub_b.start().unwrap();

    let (node_a, _rx_a) = codync_network::Node::start(&peer_dir_a, &codync_network::Connector::Private).await.unwrap();
    let (node_b, _rx_b) = codync_network::Node::start(&peer_dir_b, &codync_network::Connector::Private).await.unwrap();
    node_a.create("mac-studio").unwrap();
    let invite = node_a.invite().unwrap();
    node_b.join(&invite, "sj-node").await.unwrap();
    node_a.peers().await.unwrap();
    node_b.peers().await.unwrap();

    node_a.set_network_name(Some("team".into()));
    node_b.set_network_name(Some("team".into()));
    let slot_a = crate::network::attach_test_node(&hub_a, "team", "team", node_a);
    let slot_b = crate::network::attach_test_node(&hub_b, "team", "team", node_b);

    // 1. Reserved handle protection on hub_a (bots, send_as, sessions/reserve, cloud/claim).
    let colliding_handle = hub_a.network.handle_of("client-named-bot").expect("visible bot handle");
    assert_ne!(colliding_handle, "codync-desktop");
    assert!(colliding_handle.starts_with("codync-desktop-"), "{colliding_handle}");

    let send_as_err = hub_a.network.send_as("codync-desktop").unwrap_err().to_string();
    assert!(send_as_err.contains("reserved for client actions"), "{send_as_err}");

    let reserved_session = hub_a.network.reserve(&hub_a.store, "codync-desktop", "session:1").unwrap();
    assert_ne!(reserved_session, "codync-desktop");
    assert!(!hub_a.network.claim(&hub_a.store, "codync-desktop", "cloud:c1").unwrap());

    // 2. Non-manageTeam bots and unowned/reserved handles are rejected even when peer allows them by rule.
    slot_b
        .node
        .set_rules(vec![
            Rule::new(Access::Allow, "lead-a@mac-studio", "*").unwrap(),
            Rule::new(Access::Allow, "worker-a@mac-studio", "*").unwrap(),
            Rule::new(Access::Deny, "*@mac-studio", "*").unwrap(),
        ])
        .unwrap();

    let worker_mcp_err =
        call(&hub_a, "worker-a", "list_team", &json!({"targetHost": "sj-node"})).await.unwrap_err().to_string();
    assert!(worker_mcp_err.contains("may not manage the team"), "{worker_mcp_err}");

    let worker_rpc_err = slot_a
        .node
        .manage_call("sj-node", "worker-a", json!({"op": "list_team"}), Duration::from_secs(5))
        .await
        .unwrap_err()
        .to_string();
    assert!(worker_rpc_err.contains("not authorized to manage"), "{worker_rpc_err}");

    let client_spoof_err = slot_a
        .node
        .manage_call("sj-node", "codync-desktop", json!({"op": "create_bot"}), Duration::from_secs(5))
        .await
        .unwrap_err()
        .to_string();
    assert!(client_spoof_err.contains("reserved for client requests"), "{client_spoof_err}");

    let forged_err = slot_a
        .node
        .manage_call("sj-node", "forged", json!({"op": "list_team"}), Duration::from_secs(5))
        .await
        .unwrap_err()
        .to_string();
    assert!(forged_err.contains("isn't one of this computer's agents"), "{forged_err}");

    // 3. `remote_create_from_client` uses independent client identity (never borrows `lead-a` Allow rule).
    let client_denied =
        remote_create_from_client(&hub_a, "sj-node", &json!({"name": "Should Fail"})).await.unwrap_err().to_string();
    assert!(client_denied.contains("doesn't accept manage requests"), "{client_denied}");

    // 4. Client caller under explicit Ask rule: supports list/create/update/delete with owner approval,
    // authentic caller labels, lead-bot delete protection, and unsupported op rejection.
    slot_b
        .node
        .set_rules(vec![
            Rule::new(Access::Ask, "codync-desktop@mac-studio", "*").unwrap(),
            Rule::new(Access::Ask, "lead-a@mac-studio", "*").unwrap(),
            Rule::new(Access::Deny, "*@mac-studio", "*").unwrap(),
        ])
        .unwrap();

    let unsupported_err = slot_a
        .node
        .manage_call_client("sj-node", json!({"op": "nuke_host"}), Duration::from_secs(5))
        .await
        .unwrap_err()
        .to_string();
    assert!(unsupported_err.contains("unsupported client manage op"), "{unsupported_err}");

    let hub_b_ui = hub_b.clone();
    let responder_ui = tokio::spawn(async move { answer_next_permission(&hub_b_ui, "lead-b", "allow").await });
    let ui_created = remote_create_from_client(
        &hub_a,
        "sj-node",
        &json!({
            "name": "UI Deployed",
            "origin": "evil",
            "callerName": "Evil Caller"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let ui_detail = responder_ui.await.unwrap();
    assert!(ui_detail.contains("Requested by: Codync Desktop@mac-studio"), "{ui_detail}");
    assert!(!ui_detail.contains("Evil Caller"), "{ui_detail}");
    let ui_id = ui_created["bot"]["id"].as_str().unwrap().to_owned();
    let ui_cfg = hub_b.store.bot(&ui_id).unwrap().unwrap().config;
    assert_eq!(ui_cfg.created_by.as_deref(), Some("codync-desktop@mac-studio"));
    assert_eq!(ui_cfg.connectors, Vec::<String>::new());

    // 4b. Client list + update (with owner Approval) + delete (with owner Approval & lead protection).
    assert!(remote_list_from_client(&hub_a, "mac-studio").await.unwrap().is_none());
    let listed = remote_list_from_client(&hub_a, "sj-node").await.unwrap().unwrap();
    let listed_bots = listed["bots"].as_array().unwrap();
    assert!(listed_bots.iter().any(|b| b["id"].as_str() == Some(ui_id.as_str())));

    let hub_b_upd = hub_b.clone();
    let responder_upd = tokio::spawn(async move { answer_next_permission(&hub_b_upd, "lead-b", "allow").await });
    let updated = remote_update_from_client(
        &hub_a,
        "sj-node",
        &json!({
            "botId": ui_id,
            "name": "UI Renamed",
            "description": "Updated instructions",
            "model": Value::Null
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let upd_detail = responder_upd.await.unwrap();
    assert!(upd_detail.contains("Requested by: Codync Desktop@mac-studio"), "{upd_detail}");
    assert_eq!(updated["bot"]["name"].as_str(), Some("UI Renamed"));
    assert_eq!(hub_b.store.bot(&ui_id).unwrap().unwrap().config.description, "Updated instructions");

    let lead_del_err =
        remote_delete_from_client(&hub_a, "sj-node", &json!({"botId": "lead-b"})).await.unwrap_err().to_string();
    assert!(lead_del_err.contains("cannot delete the lead bot"), "{lead_del_err}");

    let hub_b_del_deny = hub_b.clone();
    let responder_del_deny =
        tokio::spawn(async move { answer_next_permission(&hub_b_del_deny, "lead-b", "deny").await });
    let del_denied =
        remote_delete_from_client(&hub_a, "sj-node", &json!({"botId": ui_id})).await.unwrap_err().to_string();
    let _ = responder_del_deny.await.unwrap();
    assert!(del_denied.contains("didn't allow"), "{del_denied}");
    assert!(hub_b.store.bot(&ui_id).unwrap().is_some_and(|r| !r.deleted));

    let hub_b_del = hub_b.clone();
    let responder_del = tokio::spawn(async move { answer_next_permission(&hub_b_del, "lead-b", "allow").await });
    let deleted = remote_delete_from_client(&hub_a, "sj-node", &json!({"botId": ui_id, "reason": "Cleanup"}))
        .await
        .unwrap()
        .unwrap();
    let del_detail = responder_del.await.unwrap();
    assert!(del_detail.contains("Requested by: Codync Desktop@mac-studio"), "{del_detail}");
    assert_eq!(deleted["deleted"].as_bool(), Some(true));
    assert!(hub_b.store.bot(&ui_id).unwrap().is_none_or(|r| r.deleted));

    // 5. Agent caller cannot spoof `origin` / `callerName` in payload on target approval card or notice.
    let hub_b_agent = hub_b.clone();
    let responder_agent = tokio::spawn(async move { answer_next_permission(&hub_b_agent, "lead-b", "allow").await });
    let agent_created = slot_a
        .node
        .manage_call(
            "sj-node",
            "lead-a",
            json!({
                "op": "create_bot",
                "origin": "client",
                "callerName": "Codync Desktop",
                "args": {"name": "Spoof Label Bot"}
            }),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    let agent_detail = responder_agent.await.unwrap();
    assert!(agent_detail.contains("Requested by: lead-a@mac-studio"), "{agent_detail}");
    assert!(!agent_detail.contains("Codync Desktop"), "{agent_detail}");
    let spoof_id = agent_created["bot"]["id"].as_str().unwrap();
    let spoof_cfg = hub_b.store.bot(spoof_id).unwrap().unwrap().config;
    assert_eq!(spoof_cfg.created_by.as_deref(), Some("lead-a@mac-studio"));

    let lead_b_notices: Vec<String> = hub_b
        .store
        .history("lead-b", i64::MAX, 20)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EntryKind::Notice.as_str())
        .filter_map(|e| e.data["text"].as_str().map(str::to_owned))
        .collect();
    let latest_notice =
        lead_b_notices.iter().find(|t| t.contains("Spoof Label Bot")).expect("notice for Spoof Label Bot");
    assert!(latest_notice.contains("lead-a@mac-studio"), "{latest_notice}");
    assert!(!latest_notice.contains("Codync Desktop"), "{latest_notice}");

    // 6. Direct `handle_remote` defense-in-depth checks (e.g. legacy peer omitting `managers` => `can_manage: false`).
    let peer_a = slot_a.node.id();
    for (req, expected) in [
        (
            ManageRequest {
                peer: peer_a,
                computer: "mac-studio".into(),
                caller: ManageCaller::Agent,
                from_agent: "worker-a".into(),
                can_manage: false,
                access: Access::Allow,
                payload: json!({"op": "list_team"}),
            },
            "not authorized to manage bots",
        ),
        (
            ManageRequest {
                peer: peer_a,
                computer: "mac-studio".into(),
                caller: ManageCaller::Agent,
                from_agent: "codync-desktop".into(),
                can_manage: true,
                access: Access::Allow,
                payload: json!({"op": "create_bot"}),
            },
            "reserved sender",
        ),
        (
            ManageRequest {
                peer: peer_a,
                computer: "mac-studio".into(),
                caller: ManageCaller::Agent,
                from_agent: "cloud-assistant".into(),
                can_manage: true,
                access: Access::Allow,
                payload: json!({"op": "list_team"}),
            },
            "reserved sender",
        ),
        (
            ManageRequest {
                peer: peer_a,
                computer: "mac-studio".into(),
                caller: ManageCaller::Client,
                from_agent: "lead-a".into(),
                can_manage: false,
                access: Access::Allow,
                payload: json!({"op": "create_bot"}),
            },
            "invalid client manage sender",
        ),
    ] {
        let err = handle_remote(&hub_b, req).await.unwrap_err().to_string();
        assert!(err.contains(expected), "expected {expected:?} in {err}");
    }

    slot_a.node.shutdown().await;
    slot_b.node.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn manage_avatar_image_create_update_clear_and_validation() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let dir = std::env::temp_dir().join(format!("codync-manage-avatar-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = hub(&dir);

    let encode = |fmt: ::image::ImageFormat| -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::new_rgb8(6, 6).write_to(&mut out, fmt).unwrap();
        out.into_inner()
    };
    let png_b64 = STANDARD.encode(encode(::image::ImageFormat::Png));
    let jpg_b64 = STANDARD.encode(encode(::image::ImageFormat::Jpeg));
    let webp_b64 = STANDARD.encode(encode(::image::ImageFormat::WebP));

    // create_bot with PNG data URL stores normalized PNG and includes avatarImage in create_bot & list_team.
    let created = call(
        &hub,
        "lead",
        "create_bot",
        &json!({"name": "Artisan", "avatarImage": format!("data:image/png;base64,{png_b64}")}),
    )
    .await
    .unwrap();
    let bot_id = created["bot"]["id"].as_str().unwrap().to_owned();
    let first_url = created["bot"]["avatarImage"].as_str().expect("created avatarImage").to_owned();
    assert!(first_url.starts_with("data:image/png;base64,"));
    let team = call(&hub, "lead", "list_team", &json!({})).await.unwrap();
    let listed = team["bots"].as_array().unwrap().iter().find(|b| b["id"] == bot_id).unwrap();
    assert_eq!(listed["avatarImage"], first_url);

    // Approval card detail summarizes avatar change without leaking raw base64.
    let card = describe_with_avatar(
        &hub.store,
        &Map::new(),
        &[],
        Some(&crate::icons::AvatarChange::Set { png: vec![1, 2, 3] }),
    );
    assert_eq!(card, "Avatar image: custom image");
    assert!(!card.contains(&png_b64));

    // update_bot with only avatarImage (JPEG data URL, then raw WebP base64) updates cleanly.
    let updated_jpg = call(
        &hub,
        "lead",
        "update_bot",
        &json!({"botId": bot_id, "avatarImage": format!("data:image/jpeg;base64,{jpg_b64}")}),
    )
    .await
    .unwrap();
    assert!(updated_jpg["bot"]["avatarImage"].as_str().unwrap().starts_with("data:image/png;base64,"));
    let updated_webp =
        call(&hub, "lead", "update_bot", &json!({"botId": bot_id, "avatarImage": webp_b64})).await.unwrap();
    let webp_url = updated_webp["bot"]["avatarImage"].as_str().unwrap().to_owned();
    assert!(webp_url.starts_with("data:image/png;base64,"));

    // Clearing with "" and null removes the icon.
    let cleared_empty = call(&hub, "lead", "update_bot", &json!({"botId": bot_id, "avatarImage": ""})).await.unwrap();
    assert!(cleared_empty["bot"]["avatarImage"].is_null());
    assert!(crate::icons::get_data_url(&hub.store, &format!("bot:{bot_id}")).unwrap().is_none());

    call(&hub, "lead", "update_bot", &json!({"botId": bot_id, "avatarImage": png_b64})).await.unwrap();
    let cleared_null =
        call(&hub, "lead", "update_bot", &json!({"botId": bot_id, "avatarImage": Value::Null})).await.unwrap();
    assert!(cleared_null["bot"]["avatarImage"].is_null());

    // Reject SVG, HTML, MIME spoofing, path traversal strings, and oversized input before mutating state.
    let svg_b64 = STANDARD.encode(br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#);
    let html_b64 = STANDARD.encode(b"<!DOCTYPE html><script>alert(1)</script>");
    for bad in [
        json!(format!("data:image/svg+xml;base64,{svg_b64}")),
        json!(svg_b64),
        json!(format!("data:text/html;base64,{html_b64}")),
        json!(format!("data:image/png;base64,{jpg_b64}")),
        json!("../../../etc/passwd"),
        json!("A".repeat(crate::icons::image::MAX_INPUT.div_ceil(3) * 4 + 4)),
    ] {
        assert!(call(&hub, "lead", "create_bot", &json!({"name": "Rejected", "avatarImage": bad})).await.is_err());
        assert!(call(&hub, "lead", "update_bot", &json!({"botId": bot_id, "avatarImage": bad})).await.is_err());
    }
    assert!(!hub.store.bots().unwrap().iter().any(|r| r.config.name == "Rejected"));
    assert!(crate::icons::get_data_url(&hub.store, &format!("bot:{bot_id}")).unwrap().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}
