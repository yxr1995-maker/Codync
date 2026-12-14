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
    hub.update_bot(&json!({"id": "lead", "limits": {"createdBots": {"on": true, "at": 20}}})).unwrap();
    let made = |b: &crate::store::BotRow| b.config.created_by.as_deref() == Some("lead");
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
