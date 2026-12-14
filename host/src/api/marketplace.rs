//! Marketplace methods: connectors, credentials, Composio, skills, and an agent's own gear.

use super::devices::Caller;
use super::str_arg;
use crate::agent::bot::Cmd;
use crate::hub::Hub;
use crate::market;
use crate::market::{Installed, connector_ids, enable_new};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::ops::ControlFlow;
use std::sync::Arc;

pub(super) async fn call(hub: &Arc<Hub>, caller: &Caller, method: &str, b: Value) -> Result<ControlFlow<Value, Value>> {
    Ok(ControlFlow::Break(match method {
        "credentialUpdateConnector" => {
            let id = str_arg(&b, "id")?;
            let fields = b["fields"].as_object().ok_or_else(|| anyhow!("Credential fields are required"))?;
            let rotated = market::update_connectors(&hub.store, |all| {
                let c = all.iter_mut().find(|c| c.id == id).ok_or_else(|| anyhow!("Unknown connector"))?;
                let remote = c.command.is_none();
                let values = if remote { &mut c.headers } else { &mut c.env };
                let mut changed = false;
                for (key, value) in fields {
                    if !values.contains_key(key) {
                        bail!("Unknown credential field");
                    }
                    let value = value
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= market::MAX_CREDENTIAL_BYTES)
                        .ok_or_else(|| anyhow!("Invalid credential value"))?;
                    changed |= values.get(key).is_none_or(|old| old != value);
                    values.insert(key.clone(), value.to_owned());
                }
                if remote && changed {
                    c.new_auth_revision();
                }
                Ok(remote && changed)
            })?;
            // A new key starts over: the check below (or the next message) says how it goes.
            market::health::clear(&hub.store, id);
            let ready = market::verify::verify(&hub.store, id, hub.port).await;
            // A new revision already stopped the bots' running proxies, even when the check fails.
            if ready.is_ok() || rotated {
                refresh_tools_for_bots_using(hub, id);
            }
            ready?
        }
        "credentialStatus" => market::passwords::status(&hub.store)?,
        "credentialLogins" => market::logins::list(&hub.store)?,
        "credentialSaveLogin" => {
            let login = market::logins::save(
                &hub.store,
                str_arg(&b, "site")?,
                b["username"].as_str().unwrap_or_default(),
                str_arg(&b, "password")?,
            )?;
            json!({"login": login.public()})
        }
        "credentialRemoveLogin" => {
            market::logins::remove(&hub.store, str_arg(&b, "id")?)?;
            json!({})
        }
        "credentialSetOnePassword" => {
            market::passwords::set_token(&hub.store, b["token"].as_str().unwrap_or_default()).await?
        }
        "connectorRuntime" => {
            let id = str_arg(&b, "id")?;
            // Registry-backed packages may advance between background checks;
            // refresh just before launch so the new version applies next run.
            market::refresh_connector(&hub.store, id).await;
            let epoch = market::health::epoch(&hub.store, id);
            let c = market::connectors(&hub.store)?
                .into_iter()
                .find(|c| c.id == id)
                .ok_or_else(|| anyhow!("Unknown connector"))?;
            let health = market::health::of(&hub.store, &c).map_or(Value::Null, |h| json!(h.state));
            let mut env = serde_json::Map::new();
            for (k, v) in &c.env {
                env.insert(k.clone(), market::passwords::resolve(&hub.store, v).await?.into());
            }
            json!({
                "command": c.command,
                "args": c.args,
                "env": env,
                "authRevision": c.auth_revision,
                "healthEpoch": epoch,
                "health": health,
            })
        }
        // `codync-host mcp local` couldn't start a connector for a bot's chat, or it ended before it answered: the chat says so.
        "connectorFailed" => {
            let stage = serde_json::from_value(b["stage"].clone())
                .map_err(|_| anyhow!("`stage` is `credentials`, `start` or `exited`"))?;
            market::unavailable::failed(hub, str_arg(&b, "botId")?, str_arg(&b, "id")?, stage, str_arg(&b, "error")?)?;
            json!({})
        }
        "connectorCall" => {
            market::requests::call(hub, str_arg(&b, "botId")?, str_arg(&b, "name")?, &b["arguments"]).await?
        }
        "connectorInfo" => market::connector_info(&hub.store, str_arg(&b, "registryName")?).await?,
        "connectorRequestFinish" => market::requests::finish(hub, &b).await?,
        "connectorDetails" => market::details::details(&hub.store, str_arg(&b, "id")?, hub.port).await?,
        // `codync-host mcp remote` or `mcp local` telling what the server answered.
        "connectorHealth" => {
            let state = serde_json::from_value(b["state"].clone())
                .map_err(|_| anyhow!("`state` is `ok`, `rejected` or `failed`"))?;
            let status = b["status"].as_u64().and_then(|s| u16::try_from(s).ok());
            let id = str_arg(&b, "id")?;
            let revision = str_arg(&b, "authRevision")?;
            let epoch_then = b["epoch"].as_u64();
            let change = market::health::record_in(&hub.store, id, revision, epoch_then, state, status)?;
            let current = market::connectors(&hub.store)?.into_iter().find(|c| c.id == id);
            if state == market::health::State::Rejected
                && let Some(bot) = b["botId"].as_str().filter(|s| !s.is_empty())
                && let Some(c) = current.as_ref().filter(|c| {
                    c.auth_revision == revision
                        && epoch_then.is_none_or(|then| then == market::health::epoch(&hub.store, id))
                        && market::health::of(&hub.store, c).is_some_and(|h| h.state == market::health::State::Rejected)
                })
            {
                market::health::notify_chat_rejected(hub, bot, c);
            }
            // Analytics names a catalog connector, `custom` for one added by hand: never its URL.
            let connector = current.and_then(|c| c.registry_name).unwrap_or_else(|| "custom".into());
            json!({"changed": change.is_some(), "from": change.and_then(|c| c.from), "state": state, "status": status, "connector": connector})
        }
        "connectorVerify" => market::verify::verify(&hub.store, str_arg(&b, "id")?, hub.port).await?,
        "composioCall" => {
            json!({"result": market::composio::call(&hub.store, str_arg(&b, "botId")?, str_arg(&b, "name")?, &b["arguments"]).await?})
        }
        "composioStatus" => market::composio::status(&hub.store)?,
        "setComposioKey" => market::composio::set_key(&hub.store, b["key"].as_str().unwrap_or_default()).await?,
        "composioToolkits" => {
            market::composio::toolkits(
                &hub.store,
                b["search"].as_str().unwrap_or_default(),
                b["cursor"].as_str().unwrap_or_default(),
            )
            .await?
        }
        "composioConnect" => market::composio::connect(&hub.store, str_arg(&b, "toolkit")?).await?,
        "composioConnectFields" => {
            let toolkit = str_arg(&b, "toolkit")?;
            let fields = b["fields"].as_object().ok_or_else(|| anyhow!("`fields` is required"))?;
            let before = connector_ids(&hub.store)?;
            let r = market::composio::connect_with_fields(&hub.store, toolkit, str_arg(&b, "mode")?, fields).await?;
            enable_new(hub, Installed::Connectors, &before)?;
            if r["status"] == "active" {
                let slug = r["toolkit"].as_str().unwrap_or(toolkit).to_ascii_lowercase();
                let id = format!("{}{}", market::composio::PREFIX, slug);
                market::health::clear_chat_cooldown(&id);
                refresh_tools_for_bots_using(hub, &id);
            }
            r
        }
        "composioConnection" => {
            let before = connector_ids(&hub.store)?;
            let r = market::composio::connection(&hub.store, str_arg(&b, "id")?).await?;
            enable_new(hub, Installed::Connectors, &before)?;
            if r["status"] == "active"
                && let Some(toolkit) = r["toolkit"].as_str().filter(|s| !s.is_empty())
            {
                let id = format!("{}{}", market::composio::PREFIX, toolkit.to_ascii_lowercase());
                market::health::clear_chat_cooldown(&id);
                refresh_tools_for_bots_using(hub, &id);
            }
            r
        }
        "marketConnectors" => {
            market::browse_connectors(
                &hub.store,
                b["search"].as_str().unwrap_or_default(),
                b["cursor"].as_str().unwrap_or_default(),
            )
            .await?
        }
        "marketSkills" => market::browse_skills(&hub.store).await?,
        "connectors" => market::list_connectors(&hub.store)?,
        "importConnectors" => {
            let before = connector_ids(&hub.store)?;
            let added = market::import_connectors(&hub.store, str_arg(&b, "config")?).await?;
            enable_new(hub, Installed::Connectors, &before)?;
            added
        }
        "installConnector" => {
            let before = connector_ids(&hub.store)?;
            let c = if b["registryName"].is_string() {
                market::install_connector(
                    &hub.store,
                    str_arg(&b, "registryName")?,
                    str_arg(&b, "option")?,
                    &b["inputs"],
                )
                .await?
            } else {
                market::add_custom_connector(&hub.store, &b).await?
            };
            enable_new(hub, Installed::Connectors, &before)?;
            json!({"connector": c})
        }
        "updateConnector" => {
            let id = str_arg(&b, "id")?.trim();
            let revision = auth_revision(hub, id);
            let updated = market::update_connector(&hub.store, id, &b, hub.port).await;
            // Without a check how it runs didn't change, so no bot has anything to pick up. A remote
            // edit is saved before its check: a new revision stopped the bots' proxies even if it failed.
            let refresh = match &updated {
                Ok(updated) => !updated["verify"].is_null(),
                Err(_) => auth_revision(hub, id) != revision,
            };
            if refresh {
                refresh_tools_for_bots_using(hub, id);
            }
            updated?
        }
        "connectorSignIn" => {
            // The browser can only reach this host's loopback page when it runs on this computer.
            let callback = if matches!(caller, Caller::Local) {
                market::oauth::Callback::Host
            } else {
                market::oauth::Callback::App
            };
            market::oauth::start(hub, str_arg(&b, "id")?, callback, b["showsCode"] == true).await?
        }
        "connectorSignInFinish" => {
            let c = market::oauth::finish(&hub.store, str_arg(&b, "state")?, b["code"].as_str(), b["error"].as_str())
                .await?;
            refresh_tools_for_bots_using(hub, &c.id);
            json!({"connector": c.public()})
        }
        "connectorTarget" => {
            let id = str_arg(&b, "id")?;
            match market::oauth::target(&hub.store, id, b["stale"].as_bool().unwrap_or(false)).await {
                Ok(target) => target,
                Err(error) => {
                    if let Some(bot) = b["botId"].as_str().filter(|s| !s.is_empty())
                        && let Some(c) = market::connectors(&hub.store)?.into_iter().find(|c| c.id == id)
                        && (c.oauth.as_ref().is_some_and(|o| !o.signed_in())
                            || market::health::of(&hub.store, &c)
                                .is_some_and(|h| h.state == market::health::State::Rejected))
                    {
                        market::health::notify_chat_rejected(hub, bot, &c);
                    }
                    return Err(error);
                }
            }
        }
        "removeConnector" => {
            let id = str_arg(&b, "id")?;
            match id.strip_prefix(market::composio::PREFIX) {
                Some(toolkit) => market::composio::disconnect(&hub.store, toolkit).await?,
                None => market::remove_connector(&hub.store, id)?,
            }
            json!({})
        }
        "skills" => market::list_skills(&hub.store),
        // What this agent already has in the user's home. Codync's own skills and connectors stay on the bot.
        "agentGear" => crate::agent::gear::list(b["backend"].as_str().unwrap_or("")).await,
        // Where the agent comes from on this computer: its CLI and version, or the registry build Codync runs.
        "agentInstall" => codync_agent::backends::install_info(b["backend"].as_str().unwrap_or("")).await,
        "skillDetails" => market::skill_details(&hub.store, &b).await?,
        "installSkill" => {
            let before = Installed::Skills.ids(&hub.store)?;
            let s = if b["source"].is_string() {
                market::install_skill(&hub.store, str_arg(&b, "source")?).await?
            } else {
                let text = |k: &str| b[k].as_str().unwrap_or_default();
                market::add_custom_skill(&hub.store, text("name"), text("description"), text("instructions"), None)?
                    .public()
            };
            enable_new(hub, Installed::Skills, &before)?;
            json!({"skill": s})
        }
        "importSkills" => {
            let source = str_arg(&b, "source")?.trim();
            if source.is_empty() {
                bail!("`source` is required");
            }
            if !matches!(caller, Caller::Local) && !source.starts_with("https://github.com/") {
                bail!("Local directories can only be imported from this computer.");
            }
            let subpath = b["subpath"].as_str();
            let enable_for_bots = parse_enable_for_bots(&b)?;
            let result: market::ImportSkillsResult = market::import_skills(&hub.store, source, subpath).await?;
            // Default is library-only import; never auto-enable on existing bots via `enable_new`.
            if !enable_for_bots.is_empty() {
                let added_ids: Vec<String> =
                    result.added.iter().filter_map(|s| s["id"].as_str().map(str::to_owned)).collect();
                if !added_ids.is_empty() {
                    for bot_id in &enable_for_bots {
                        let valid = hub
                            .store
                            .bot(bot_id)?
                            .is_some_and(|row| !row.deleted && !row.config.is_group() && !row.config.is_thread());
                        if valid {
                            market::turn_on(hub, Installed::Skills, &added_ids, Some(bot_id))?;
                        }
                    }
                }
            }
            json!({
                "added": result.added,
                "skipped": result.skipped,
                "errors": result.errors,
                "items": market::list_skills(&hub.store)["items"],
            })
        }
        "removeSkill" => {
            market::remove_skill(&hub.store, str_arg(&b, "id")?)?;
            json!({})
        }
        _ => return Ok(ControlFlow::Continue(b)),
    }))
}

/// A connector reaches an agent as part of its tools, so a bot that has it turned on asks for them
/// again. An agent that can resume restarts whole before its next turn; one that can't starts again
/// once its turn ends, in a new session told the conversation so far. No other bot is touched. The
/// change is already saved, so a bot that can't hear of it is logged and doesn't stop the others.
pub(crate) fn refresh_tools_for_bots_using(hub: &Hub, id: &str) {
    let bots = match market::bots_using(&hub.store, id) {
        Ok(bots) => bots,
        Err(error) => {
            tracing::warn!(connector = id, error = format!("{error:#}"), "couldn't list the bots using a connector");
            return;
        }
    };
    // A bot's group chats have its connectors too; one without an actor takes them at its next room turn.
    let rooms = crate::chat::group::chats::all(&hub.store);
    let rooms = rooms
        .into_iter()
        .filter(|room| bots.iter().any(|row| Some(row.config.id.as_str()) == room.thread_of.as_deref()));
    for room in rooms {
        let _ = hub.send_cmd(&room.id, Cmd::RefreshTools);
    }
    for row in bots {
        if let Err(error) = hub.send_cmd(&row.config.id, Cmd::RefreshTools) {
            tracing::warn!(bot = %row.config.id, error = format!("{error:#}"), "couldn't refresh a bot's tools");
        }
    }
}

fn auth_revision(hub: &Hub, id: &str) -> Option<String> {
    market::connectors(&hub.store).ok()?.into_iter().find(|c| c.id == id).map(|c| c.auth_revision)
}

fn parse_enable_for_bots(b: &Value) -> Result<Vec<String>> {
    let raw = &b["enableForBots"];
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let items = raw.as_array().ok_or_else(|| anyhow!("`enableForBots` must be an array of bot ids"))?;
    let mut out = Vec::new();
    for item in items {
        let id = item.as_str().ok_or_else(|| anyhow!("`enableForBots` must contain string bot ids"))?.trim();
        if !id.is_empty() && !out.iter().any(|seen| seen == id) {
            out.push(id.to_owned());
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "connector_credentials_tests.rs"]
mod credential_tests;

#[cfg(test)]
mod import_skills_tests {
    use super::*;
    use crate::analytics::{answered, observe_call};
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Scope, Store};
    use std::path::{Path, PathBuf};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct InstalledSkillsCleanup(Vec<String>);

    impl Drop for InstalledSkillsCleanup {
        fn drop(&mut self) {
            let base = crate::service::data_dir().join("skills");
            for id in &self.0 {
                let _ = std::fs::remove_dir_all(base.join(id));
            }
        }
    }

    fn test_hub(dir: &Path) -> Arc<Hub> {
        let store = Store::open(Path::new(":memory:")).expect("memory store");
        for id in ["bot-a", "bot-b"] {
            let cfg: BotConfig = serde_json::from_value(json!({
                "id": id,
                "name": id,
                "backend": "fixture",
                "command": "true",
                "cwd": dir,
                "notify": false,
            }))
            .expect("bot config");
            store.save_bot(&cfg).expect("save bot");
        }
        let hub = Hub::new(store, "test".into(), Identity::load_or_create(dir).expect("identity"), "test".into(), 0);
        hub.start().expect("start hub");
        hub
    }

    #[tokio::test]
    async fn import_skills_defaults_off_for_existing_bots_and_respects_enable_for_bots() {
        let root = TempDirGuard::new("codync-api-import-skills");
        let pack = root.0.join("pack");
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let skill_name = format!("api-skill-{tag}");
        let skill_dir = pack.join("skills").join(&skill_name);
        std::fs::create_dir_all(skill_dir.join("references")).expect("mkdir skill");
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {skill_name}\ndescription: \"API import test\"\n---\n\n# Body\n"),
        )
        .expect("write SKILL.md");
        std::fs::write(skill_dir.join("references/guide.md"), "guide\n").expect("write ref");

        let hub_dir = root.0.join("hub");
        std::fs::create_dir_all(&hub_dir).expect("mkdir hub");
        let hub = test_hub(&hub_dir);
        let mut cleanup = InstalledSkillsCleanup(Vec::new());

        // 1. Default import without enableForBots leaves all existing bots' cfg.skills empty.
        let ControlFlow::Break(res) =
            call(&hub, &Caller::Local, "importSkills", json!({"source": pack.to_string_lossy()}))
                .await
                .expect("importSkills default")
        else {
            panic!("expected Break");
        };
        let added = res["added"].as_array().expect("added array");
        assert_eq!(added.len(), 1);
        let imported_id = added[0]["id"].as_str().expect("id").to_owned();
        cleanup.0.push(imported_id.clone());
        assert!(res["items"].as_array().is_some_and(|items| items.iter().any(|i| i["id"] == imported_id)));
        assert_eq!(hub.store.bot("bot-a").expect("bot-a").expect("row").config.skills, Vec::<String>::new());
        assert_eq!(hub.store.bot("bot-b").expect("bot-b").expect("row").config.skills, Vec::<String>::new());

        // 2. Targeted import with enableForBots enables ONLY bot-a, leaving bot-b untouched.
        let pack2 = root.0.join("pack2");
        let second_skill_name = format!("api-skill2-{tag}");
        let second_skill_dir = pack2.join("skills").join(&second_skill_name);
        std::fs::create_dir_all(&second_skill_dir).expect("mkdir skill2");
        std::fs::write(
            second_skill_dir.join("SKILL.md"),
            format!("---\nname: {second_skill_name}\ndescription: \"Targeted import\"\n---\n\n# Body 2\n"),
        )
        .expect("write SKILL.md 2");

        let ControlFlow::Break(res2) = call(
            &hub,
            &Caller::Local,
            "importSkills",
            json!({"source": pack2.to_string_lossy(), "enableForBots": ["bot-a"]}),
        )
        .await
        .expect("importSkills targeted") else {
            panic!("expected Break");
        };
        let added2 = res2["added"].as_array().expect("added2 array");
        assert_eq!(added2.len(), 1);
        let id2 = added2[0]["id"].as_str().expect("id2").to_owned();
        cleanup.0.push(id2.clone());
        assert_eq!(hub.store.bot("bot-a").expect("bot-a").expect("row").config.skills, vec![id2]);
        assert_eq!(hub.store.bot("bot-b").expect("bot-b").expect("row").config.skills, Vec::<String>::new());

        // 3. Remote caller cannot import local directories.
        let remote = Caller::Device { key: "dev1".into(), scopes: vec![Scope::Control] };
        let err = call(&hub, &remote, "importSkills", json!({"source": pack.to_string_lossy()}))
            .await
            .expect_err("remote local path must be refused");
        assert!(err.to_string().contains("this computer"));

        // 4. Analytics event sanitizes URL and path.
        let (event, props) = observe_call(
            &hub,
            &Caller::Local,
            "importSkills",
            &json!({"source": pack.to_string_lossy(), "subpath": "skills"}),
        )
        .expect("observe local");
        let out = answered(event, props, &res).expect("answered");
        let serialized = Value::Object(out).to_string();
        assert!(!serialized.contains(&pack.to_string_lossy().to_string()));
        assert!(serialized.contains("\"kind\":\"local\""));
        assert!(serialized.contains("\"added\":1"));

        let (gh_event, gh_props) = observe_call(
            &hub,
            &Caller::Local,
            "importSkills",
            &json!({"source": "https://github.com/acme/private-skills"}),
        )
        .expect("observe github");
        let gh_out = answered(gh_event, gh_props, &res).expect("answered github");
        let gh_serialized = Value::Object(gh_out).to_string();
        assert!(!gh_serialized.contains("private-skills") && !gh_serialized.contains("github.com"));
        assert!(gh_serialized.contains("\"kind\":\"github\""));
    }
}
