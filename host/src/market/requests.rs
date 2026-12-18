//! Durable, non-secret connection requests. Only the client submits credentials;
//! tools receive status, never credential values.
use super::connectors;
use crate::analytics::{self, Event};
use crate::prompt::NoteKind;
use crate::{
    agent::bot::Cmd,
    hub::Hub,
    store::{Entry, EntryKind, Lane, now_ms},
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

pub const INSTRUCTIONS: &str = "Connect external services with search_connectors, list_connectors and request_connection. To update an installed connector's key use request_secret. To sign in to a website or app on the screen, check list_logins, ask with request_login if it's missing, then type it with the computer tool type_login. Requests appear as secure cards in the user's conversation. Never ask for passwords or keys in ordinary chat or tool arguments. After requesting, finish your turn and wait; Codync resumes you after the user completes setup.";
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum RequestKind {
    Connection,
    Secret,
    App,
    Login,
    /// The bot's own agent (Claude Code…) needs signing in; posted by the host, not a tool.
    Agent,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum RequestStatus {
    Pending,
    Ready,
    Cancelled,
    /// A password, login or connector request nobody answered in [`MAX_AGE`].
    Expired,
}

fn has_status(request: &Value, status: RequestStatus) -> bool {
    serde_json::from_value::<RequestStatus>(request["status"].clone()).ok() == Some(status)
}

pub(super) const MAX_AGE: i64 = 24 * 60 * 60 * 1000;
static MUTATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn tools() -> Value {
    json!([
        {"name":"search_connectors","description":"Find registry connectors by service name.","inputSchema":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}},
        {"name":"list_connectors","description":"List installed connectors without credentials.","inputSchema":{"type":"object","properties":{}}},
        {"name":"request_connection","description":"Invite the user to install or authorize a connector. Supply either registryName from search or connectorId from the installed list.","inputSchema":{"type":"object","properties":{"registryName":{"type":"string"},"connectorId":{"type":"string"},"reason":{"type":"string"}},"required":["reason"]}},
        {"name":"request_app","description":"Invite the user to connect a hosted app through Composio, for example gmail or slack.","inputSchema":{"type":"object","properties":{"toolkit":{"type":"string"},"reason":{"type":"string"}},"required":["toolkit","reason"]}},
        {"name":"list_logins","description":"List saved website and app logins (site and username; never passwords).","inputSchema":{"type":"object","properties":{}}},
        {"name":"request_login","description":"Ask the user to save a login for a website or app, e.g. github.com. They fill it in on a secure card; you never see the password. Then use the computer tool type_login.","inputSchema":{"type":"object","properties":{"site":{"type":"string","description":"The website's domain, or the app's name."},"reason":{"type":"string"}},"required":["site","reason"]}},
        {"name":"request_secret","description":"Ask the user to securely provide a credential for an installed connector. The value goes directly to that connector and is never returned to you.","inputSchema":{"type":"object","properties":{"connectorId":{"type":"string"},"field":{"type":"string"},"location":{"type":"string","enum":["env","header"]},"reason":{"type":"string"}},"required":["connectorId","field","location","reason"]}},
        {"name":"request_custom_connector","description":"Ask the user to add a custom remote MCP connector by URL. Name the headers it needs in headerNames; never send header values. The user fills them in on a secure card.","inputSchema":{"type":"object","properties":{"name":{"type":"string","description":"Connector name the user will see."},"description":{"type":"string"},"url":{"type":"string","description":"HTTPS MCP endpoint, or HTTP on a loopback address."},"auth":{"type":"string","enum":["none","header"],"description":"Use header to ask the user for headerNames, or none for an anonymous connector."},"headerNames":{"type":"array","items":{"type":"string"},"maxItems":16,"description":"Header names the server needs, without values."},"reason":{"type":"string"}},"required":["name","url","reason"],"additionalProperties":false}}
    ])
}

pub async fn call(hub: &Arc<Hub>, bot: &str, name: &str, args: &Value) -> Result<Value> {
    hub.store.bot(bot)?.filter(|b| !b.deleted && !b.config.is_group()).ok_or_else(|| anyhow!("unknown bot"))?;
    // A card a group chat raises in its room is its bot's: the bot's connectors change, and the room shows who.
    let asker = crate::chat::work::chat_owner(hub, bot);
    match name {
        "search_connectors" => super::browse_connectors(&hub.store, text(args, "query")?, "").await,
        "list_connectors" => super::list_connectors(&hub.store),
        "list_logins" => super::logins::list(&hub.store),
        "request_login" => {
            let site = super::logins::normalize_site(text(args, "site")?);
            if site.is_empty() || site.len() > 200 {
                bail!("Give the website's domain or the app's name");
            }
            let lane = hub.runtime(bot).lane.unwrap_or_else(|| Lane::main(bot));
            let reason: String = text(args, "reason")?.chars().take(400).collect();
            let entry = hub
                .add_entry(
                    &lane,
                    EntryKind::Notice,
                    hub.store.max_turn(&asker),
                    &json!({"text":reason,"connectionRequest":{"kind":RequestKind::Login,"status":RequestStatus::Pending,"title":site,"site":site,"botId":asker}}),
                )
                .ok_or_else(|| anyhow!("Could not save login request"))?;
            Ok(json!({"requestId":entry.id,"status":"waitingForUser"}))
        }
        "request_app" => {
            let toolkit = text(args, "toolkit")?.to_ascii_lowercase();
            if toolkit.len() > 100 || !toolkit.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
                bail!("Invalid app identifier");
            }
            let lane = hub.runtime(bot).lane.unwrap_or_else(|| Lane::main(bot));
            let reason: String = text(args, "reason")?.chars().take(400).collect();
            // The card shows the app's own name and logo when Composio lists it.
            let listed = super::composio::toolkits(&hub.store, &toolkit, "")
                .await
                .ok()
                .and_then(|v| v["items"].as_array()?.iter().find(|t| t["slug"] == toolkit.as_str()).cloned());
            let title = listed.as_ref().and_then(|t| t["name"].as_str()).unwrap_or(&toolkit).to_owned();
            let logo = listed.as_ref().map_or(Value::Null, |t| t["logo"].clone());
            let entry = hub.add_entry(&lane,EntryKind::Notice,hub.store.max_turn(&asker),&json!({"text":reason,"connectionRequest":{
                "kind":RequestKind::App,"status":RequestStatus::Pending,"title":title,"logo":logo,"botId":asker,"toolkit":toolkit,"connectorId":format!("{}{}",super::composio::PREFIX,toolkit)
            }})).ok_or_else(|| anyhow!("Could not save connection request"))?;
            Ok(json!({"requestId":entry.id,"status":"waitingForUser"}))
        }
        "request_connection" | "request_secret" => {
            let installed = args["connectorId"].as_str().filter(|s| !s.is_empty());
            let (title, registry) = if let Some(id) = installed {
                let c = connectors(&hub.store)?
                    .into_iter()
                    .find(|c| c.id == id)
                    .ok_or_else(|| anyhow!("unknown connector"))?;
                (c.name, c.registry_name)
            } else {
                let registry = text(args, "registryName")?;
                let item = super::connector_info(&hub.store, registry).await?;
                (item["title"].as_str().unwrap_or(registry).to_owned(), Some(registry.to_owned()))
            };
            let secret = name == "request_secret";
            if secret {
                if installed.is_none() {
                    bail!("A secret request needs an installed connector");
                }
                let field = text(args, "field")?;
                if field.len() > 128 || !field.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                    bail!("Invalid credential field");
                }
                if !matches!(text(args, "location")?, "env" | "header") {
                    bail!("Invalid credential destination");
                }
            }
            let lane = hub.runtime(bot).lane.unwrap_or_else(|| Lane::main(bot));
            let request = json!({"kind":if secret {RequestKind::Secret} else {RequestKind::Connection}, "status":RequestStatus::Pending, "title":title,
                "registryName":registry, "connectorId":installed, "botId":asker,
                "field":if secret {args["field"].clone()} else {Value::Null},
                "location":if secret {args["location"].clone()} else {Value::Null}});
            let reason: String = text(args, "reason")?.chars().take(400).collect();
            let entry = hub
                .add_entry(
                    &lane,
                    EntryKind::Notice,
                    hub.store.max_turn(&asker),
                    &json!({"text":reason,"connectionRequest":request}),
                )
                .ok_or_else(|| anyhow!("Could not save connection request"))?;
            Ok(json!({"requestId":entry.id,"status":"waitingForUser"}))
        }
        "request_custom_connector" => request_custom_connector(hub, bot, &asker, args),
        _ => bail!("Unknown connection tool"),
    }
}

/// A custom connector is a card the user completes; model arguments may name headers but never
/// carry their values.
fn request_custom_connector(hub: &Arc<Hub>, bot: &str, asker: &str, args: &Value) -> Result<Value> {
    args.as_object().ok_or_else(|| anyhow!("`arguments` must be an object"))?;
    if contains_custom_secret_key(args) {
        bail!("`header` values are not accepted from a bot");
    }
    let name = text(args, "name")?.trim();
    if name.is_empty() {
        bail!("`name` is required");
    }
    if name.chars().count() > 80 {
        bail!("`name` is too long");
    }
    let description = match args.get("description") {
        None | Some(Value::Null) => "",
        Some(Value::String(description)) => description.trim(),
        Some(_) => bail!("`description` is a string"),
    };
    if description.chars().count() > 400 {
        bail!("`description` is too long");
    }
    let url = text(args, "url")?.trim();
    super::custom::validate_url(url)?;
    let reason = text(args, "reason")?.trim();
    if reason.is_empty() {
        bail!("`reason` is required");
    }
    if reason.chars().count() > 200 {
        bail!("`reason` is too long");
    }
    if reason.to_ascii_lowercase().contains("bearer ") {
        bail!("`reason` must not contain a credential");
    }
    let auth = args["auth"].as_str().unwrap_or("none");
    let mut header_names: Vec<String> = Vec::new();
    let raw_header_names = match args.get("headerNames") {
        None | Some(Value::Null) => None,
        Some(Value::Array(names)) => Some(names),
        Some(_) => bail!("`headerNames` must be an array"),
    };
    for value in raw_header_names.into_iter().flatten() {
        let name = value.as_str().ok_or_else(|| anyhow!("`headerNames` are strings"))?.trim();
        reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| anyhow!("Invalid header name"))?;
        if header_names.iter().any(|seen| seen.eq_ignore_ascii_case(name)) {
            bail!("`headerNames` must be unique ignoring case");
        }
        header_names.push(name.to_owned());
    }
    match auth {
        "none" => {
            if !header_names.is_empty() {
                bail!("`headerNames` must be empty when auth is none");
            }
        }
        "header" => {
            if header_names.is_empty() {
                bail!("`headerNames` is required");
            }
            if header_names.len() > 16 {
                bail!("`headerNames` is too long");
            }
        }
        _ => bail!("`auth` is none or header; OAuth connectors are added in Extensions"),
    }
    let lane = hub.runtime(bot).lane.unwrap_or_else(|| Lane::main(bot));
    let request = json!({
        "kind": RequestKind::Connection,
        "status": RequestStatus::Pending,
        "title": name,
        "botId": asker,
        "custom": {
            "name": name,
            "description": description,
            "url": url,
            "auth": auth,
            "headerNames": header_names,
        }
    });
    let entry = hub
        .add_entry(
            &lane,
            EntryKind::Notice,
            hub.store.max_turn(asker),
            &json!({"text": reason, "connectionRequest": request}),
        )
        .ok_or_else(|| anyhow!("Could not save connection request"))?;
    Ok(json!({"requestId": entry.id, "status": "waitingForUser"}))
}

fn is_custom_secret_key(key: &str) -> bool {
    let key = key.trim().to_ascii_lowercase();
    let secret_field = ["pass", "word"].concat();
    matches!(
        key.as_str(),
        "headers"
            | "headervalues"
            | "value"
            | "values"
            | "token"
            | "accesstoken"
            | "refreshtoken"
            | "clientsecret"
            | "env"
            | "fields"
            | "password"
            | "authorization"
    ) || key.contains("token")
        || key.contains("secret")
        || key.contains("password")
        || key.contains(&secret_field)
        || key.contains("apikey")
        || key.contains("authorization")
        || key.contains("credential")
}

fn contains_custom_secret_key(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            fields.iter().any(|(key, value)| is_custom_secret_key(key) || contains_custom_secret_key(value))
        }
        Value::Array(values) => values.iter().any(contains_custom_secret_key),
        _ => false,
    }
}

/// Expires the password, login and connector requests older than [`MAX_AGE`], now and every ten minutes, so none
/// keeps its bot's dot for good.
pub fn watch_age(hub: &Arc<Hub>) {
    let hub = Arc::clone(hub);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_mins(10));
        loop {
            tick.tick().await;
            if let Err(error) = expire_old(&hub, now_ms()).await {
                tracing::warn!(error = format!("{error:#}"), "couldn't expire old requests");
            }
        }
    });
}

async fn expire_old(hub: &Hub, now: i64) -> Result<()> {
    let _guard = MUTATION.lock().await;
    for card in hub.store.requests_waiting_since_before(now - MAX_AGE)? {
        let kind = card.data["connectionRequest"]["kind"].clone();
        // Read again under the emission lock: a rewind or answer since the query above leaves the card as it is.
        let mut expired = false;
        hub.edit_entry(&card.id, |e| {
            if e.data["removed"] == true || !has_status(&e.data["connectionRequest"], RequestStatus::Pending) {
                return Ok(false);
            }
            e.data["connectionRequest"]["status"] = serde_json::to_value(RequestStatus::Expired)?;
            expired = true;
            Ok(true)
        })?;
        if expired {
            let properties = serde_json::Map::from_iter([("kind".to_owned(), kind)]);
            analytics::capture(hub, Event::ConnectionRequestExpired, properties);
        }
    }
    Ok(())
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key].as_str().filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("{key} is required"))
}

fn pending(hub: &Hub, id: &str, cancelling: bool) -> Result<Entry> {
    let e = hub.store.entry(id).ok_or_else(|| anyhow!("Unknown connection request"))?;
    if !has_status(&e.data["connectionRequest"], RequestStatus::Pending) {
        bail!("This request is already completed or cancelled");
    }
    // An agent sign-in card doesn't expire; each message it holds does (`agent_sign_in`).
    let agent = serde_json::from_value(e.data["connectionRequest"]["kind"].clone()).ok() == Some(RequestKind::Agent);
    if !cancelling && !agent && now_ms() - e.created_at > MAX_AGE {
        bail!("This request expired. Ask the bot for a new request.");
    }
    let bot = text(&e.data["connectionRequest"], "botId")?;
    hub.store.bot(bot)?.filter(|b| !b.deleted).ok_or_else(|| anyhow!("The requesting bot was removed"))?;
    Ok(e)
}

pub async fn finish(hub: &Arc<Hub>, args: &Value) -> Result<Value> {
    let _guard = MUTATION.lock().await;
    let id = text(args, "entryId")?;
    if let Some(entry) = hub.store.entry(id)
        && has_status(&entry.data["connectionRequest"], RequestStatus::Ready)
    {
        return Ok(json!({"entry":entry}));
    }
    let e = pending(hub, id, args["cancel"] == true)?;
    let request = &e.data["connectionRequest"];
    let kind: RequestKind = serde_json::from_value(request["kind"].clone())?;
    if args["cancel"] == true {
        let mut data = e.data.clone();
        data["connectionRequest"]["status"] = serde_json::to_value(RequestStatus::Cancelled)?;
        return Ok(json!({"entry":hub.set_entry(id, &data).ok_or_else(|| anyhow!("Could not cancel request"))?}));
    }
    if kind == RequestKind::Agent {
        let backend = text(request, "backend")?;
        if !super::agent_sign_in::confirm(hub, backend, request["loginProfile"].as_str()).await? {
            bail!("{} isn't signed in yet.", request["title"].as_str().unwrap_or("The agent"));
        }
        return Ok(json!({"entry": hub.store.entry(id)}));
    }
    if kind == RequestKind::Login {
        let login = super::logins::save(
            &hub.store,
            text(request, "site")?,
            args["username"].as_str().unwrap_or_default(),
            text(args, "value")?,
        )?;
        let note = format!(
            "Login for {} saved as `{}`{}. Type it with the computer tool type_login; the password is never shown to you. Continue your work.",
            login.site,
            login.id,
            if login.username.is_empty() { String::new() } else { format!(" (username {})", login.username) }
        );
        return complete(hub, &e, id, NoteKind::Login, &note);
    }
    if kind == RequestKind::Connection && request["custom"].is_object() {
        let mut definition = request["custom"].clone();
        let expected_names = request["custom"]["headerNames"].as_array().cloned().unwrap_or_default();
        let submitted = match args.get("headers") {
            None | Some(Value::Null) => serde_json::Map::new(),
            Some(Value::Object(headers)) => headers.clone(),
            Some(_) => bail!("`headers` must be an object"),
        };
        let auth = request["custom"]["auth"].as_str().unwrap_or("none");
        if auth == "header" {
            if submitted.len() != expected_names.len()
                || expected_names.iter().any(|name| {
                    name.as_str().is_none_or(|expected| {
                        !submitted.keys().any(|submitted| submitted.eq_ignore_ascii_case(expected))
                    })
                })
            {
                bail!("Submitted headers must match the requested header names");
            }
        } else if auth != "none" || !submitted.is_empty() {
            bail!("This custom connector request does not accept these credentials");
        }
        definition["headers"] = Value::Object(submitted);
        let installed = super::request_custom_connector(&hub.store, &definition).await?;
        let connector_id =
            installed["connector"]["id"].as_str().ok_or_else(|| anyhow!("Could not install the custom connector"))?;
        return enable_and_resume(hub, &e, id, connector_id, request["title"].as_str().unwrap_or("Connector"));
    }
    let connector_id = request["connectorId"]
        .as_str()
        .or(args["connectorId"].as_str())
        .ok_or_else(|| anyhow!("Choose a connector"))?;
    if kind != RequestKind::App {
        super::update_connectors(&hub.store, |all| {
            let c = all.iter_mut().find(|c| c.id == connector_id).ok_or_else(|| anyhow!("Unknown connector"))?;
            if request["connectorId"].is_null() && request["registryName"].as_str() != c.registry_name.as_deref() {
                bail!("This connector does not match the request");
            }
            if kind == RequestKind::Secret {
                let value = text(args, "value")?;
                if value.len() > super::MAX_CREDENTIAL_BYTES {
                    bail!("Credential is too large");
                }
                let field = text(request, "field")?.to_owned();
                match text(request, "location")? {
                    "env" if c.command.is_some() => {
                        c.env.insert(field, value.to_owned());
                    }
                    "header" if c.url.is_some() => {
                        c.headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&field));
                        c.headers.insert(field, value.to_owned());
                        // A secure secret submission is an explicit user choice of header auth,
                        // even when the header has a service-specific name.
                        if super::header_auth_enabled(Some(&hub.store)) {
                            c.oauth = None;
                            c.new_auth_revision();
                        }
                    }
                    _ => bail!("Credential destination does not match this connector"),
                }
            }
            Ok(())
        })?;
        if kind == RequestKind::Secret {
            super::health::clear(&hub.store, connector_id);
        }
    }
    super::verify::verify(&hub.store, connector_id, hub.port).await?;
    enable_and_resume(hub, &e, id, connector_id, request["title"].as_str().unwrap_or("Connector"))
}

/// Turns a verified connector on for the bot that asked and resumes it once.
fn enable_and_resume(hub: &Arc<Hub>, e: &Entry, id: &str, connector_id: &str, title: &str) -> Result<Value> {
    let request = &e.data["connectionRequest"];
    let bot = text(request, "botId")?;
    let row = hub.store.bot(bot)?.ok_or_else(|| anyhow!("Unknown bot"))?;
    let mut enabled = row.config.connectors;
    if !enabled.iter().any(|s| s == connector_id) {
        enabled.push(connector_id.to_owned());
    }
    hub.update_bot(&json!({"id":bot,"connectors":enabled}))?;
    hub.send_cmd(bot, Cmd::RefreshTools)?;
    let note = format!(
        "Connection setup completed: {title}. Credentials were submitted securely and are not in this conversation. Continue your work."
    );
    complete(hub, e, id, NoteKind::Connection, &note)
}

/// Marks a request ready and resumes its bot once with `note`.
/// The chat shows `note` as written; the bot reads it as a `<codync_note>` of `kind` (a site, a username and a
/// connector's title are outside words).
fn complete(hub: &Arc<Hub>, e: &Entry, id: &str, kind: NoteKind, note: &str) -> Result<Value> {
    let bot = text(&e.data["connectionRequest"], "botId")?.to_owned();
    let mut data = e.data.clone();
    data["connectionRequest"]["status"] = serde_json::to_value(RequestStatus::Ready)?;
    let entry = hub.set_entry(id, &data).ok_or_else(|| anyhow!("Could not complete request"))?;
    let lane = Lane::main(&e.bot_id);
    let text = kind.element().data(note).to_string();
    let (ack, added) = hub.add_entry_once(
        &format!("connection-ack-{id}"),
        &lane,
        EntryKind::User,
        0,
        // Written for the user, not by them: memory doesn't take it as their words. A resend reads `told`.
        &json!({"text": note, (crate::chat::prompt::TOLD): &text, "status": "queued", "from": "host"}),
    )?;
    if added {
        hub.send_cmd(&resumed(hub, e, &bot)?, Cmd::Send { lane, entry_id: ack.id, text })?;
    }
    Ok(json!({"entry":entry}))
}

/// Who goes on after `bot`'s request `e`: the bot, or for a card in a group its group chat there, which asked, set
/// up as the bot is now (`chat::group::chats`).
fn resumed(hub: &Arc<Hub>, e: &Entry, bot: &str) -> Result<String> {
    if !hub.store.bot(&e.bot_id)?.is_some_and(|row| row.config.is_group()) {
        return Ok(bot.to_owned());
    }
    let member = hub.store.bot(bot)?.filter(|row| !row.deleted).ok_or_else(|| anyhow!("Unknown bot"))?.config;
    let group = hub.store.bot(&e.bot_id)?.map(|row| row.config.members).unwrap_or_default();
    if !group.iter().any(|m| m == bot) {
        bail!("The requesting bot left the group");
    }
    Ok(crate::chat::group::chats::sync(hub, &e.bot_id, &member)?.0)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::store::{BotConfig, Store};
    use std::path::{Path, PathBuf};

    pub(in crate::market) fn fixture() -> (Arc<Hub>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("codync-credentials-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team_agent.py");
        let cfg: BotConfig = serde_json::from_value(json!({"id":"bot","name":"bot","backend":"fixture","cwd":dir,"command":codync_agent::shell::python(&agent),"notify":false})).unwrap();
        store.save_bot(&cfg).unwrap();
        let python = if cfg!(windows) { "python" } else { "python3" };
        let c: super::super::Connector = serde_json::from_value(json!({"id":"fixture","name":"Fixture","command":python,"args":[PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/credential_mcp.py")]})).unwrap();
        super::super::save_connectors(&store, &[c]).unwrap();
        let hub = Hub::new(
            store,
            "test".into(),
            crate::remote::identity::Identity::load_or_create(&dir).unwrap(),
            "test".into(),
            19222,
        );
        hub.start().unwrap();
        (hub, dir)
    }

    #[tokio::test]
    async fn secure_submission_enables_connector_and_resumes_only_once() {
        let (hub, dir) = fixture();
        let r = call(
            &hub,
            "bot",
            "request_secret",
            &json!({"connectorId":"fixture","field":"API_KEY","location":"env","reason":"Connect the test service"}),
        )
        .await
        .unwrap();
        let id = r["requestId"].as_str().unwrap();
        let submitted = json!({"entryId":id,"value":"test-private-key"});
        let first = finish(&hub, &submitted).await.unwrap();
        assert_eq!(first["entry"]["data"]["connectionRequest"]["status"], "ready");
        assert!(!first.to_string().contains("test-private-key"));
        assert!(hub.store.bot("bot").unwrap().unwrap().config.connectors.contains(&"fixture".to_owned()));
        assert!(!hub.store.kv_read("connectors").unwrap().unwrap().contains("test-private-key"));
        finish(&hub, &submitted).await.unwrap();
        let history = hub.store.history("bot", i64::MAX, 100).unwrap();
        assert_eq!(history.iter().filter(|e| e.id == format!("connection-ack-{id}")).count(), 1);
        assert!(!serde_json::to_string(&history).unwrap().contains("test-private-key"));
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A request a member makes from its group chat in a group is the member's, in the room.
    #[tokio::test]
    async fn a_request_from_a_group_chat_is_its_bots_in_the_room() {
        let (hub, dir) = fixture();
        let group = hub
            .create_bot(
                serde_json::from_value(json!({"id":"","kind":"group","name":"Crew","members":["bot"]})).unwrap(),
            )
            .unwrap();
        let group = group["id"].as_str().unwrap().to_owned();
        let member = hub.store.bot("bot").unwrap().unwrap().config;
        let (thread, ..) = crate::chat::group::chats::sync(&hub, &group, &member).unwrap();
        hub.set_runtime(&thread, |r| r.lane = Some(Lane::main(&group)));
        let r = call(
            &hub,
            &thread,
            "request_secret",
            &json!({"connectorId":"fixture","field":"API_KEY","location":"env","reason":"Connect the test service"}),
        )
        .await
        .unwrap();
        let id = r["requestId"].as_str().unwrap();
        let card = hub.store.entry(id).unwrap();
        assert_eq!((card.bot_id.as_str(), &card.data["connectionRequest"]["botId"]), (group.as_str(), &json!("bot")));
        finish(&hub, &json!({"entryId":id,"value":"test-private-key"})).await.unwrap();
        assert!(hub.store.bot("bot").unwrap().unwrap().config.connectors.contains(&"fixture".to_owned()));
        let synced = hub.store.bot(&thread).unwrap().unwrap().config;
        assert!(synced.connectors.contains(&"fixture".to_owned()), "its group chat goes on with the connector");
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn remote_control_devices_cannot_retrieve_credentials_or_forge_requests() {
        let caller =
            crate::api::devices::Caller::Device { key: "test".into(), scopes: vec![crate::store::Scope::Control] };
        for method in ["connectorRuntime", "connectorTarget", "connectorCall", "updateConnector"] {
            assert!(crate::api::devices::permit(&caller, method).is_err());
        }
        assert!(crate::api::devices::permit(&caller, "connectorRequestFinish").is_ok());
    }

    #[tokio::test]
    async fn a_request_nobody_answers_expires_after_a_day() {
        let (hub, dir) = fixture();
        let r = call(&hub, "bot", "request_login", &json!({"site":"github.com","reason":"Sign in"})).await.unwrap();
        let id = r["requestId"].as_str().unwrap();
        expire_old(&hub, now_ms()).await.unwrap();
        assert_eq!(hub.store.badge("bot", i64::MAX).waiting, 1, "still within its day");
        expire_old(&hub, now_ms() + MAX_AGE + 1000).await.unwrap();
        let card = hub.store.entry(id).unwrap();
        assert_eq!(card.data["connectionRequest"]["status"], "expired");
        assert_eq!(hub.store.badge("bot", i64::MAX).waiting, 0);
        // One a rewind took back no longer waits: it isn't expired, or counted, a day later.
        let r = call(&hub, "bot", "request_login", &json!({"site":"gitlab.com","reason":"Sign in"})).await.unwrap();
        let taken = hub.store.entry(r["requestId"].as_str().unwrap()).unwrap();
        hub.rewind_entries("bot", taken.seq, taken.turn).unwrap();
        expire_old(&hub, now_ms() + MAX_AGE + 1000).await.unwrap();
        assert_eq!(hub.store.entry(&taken.id).unwrap().data["connectionRequest"]["status"], "pending");
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn saved_login_resumes_the_bot_without_its_password() {
        let (hub, dir) = fixture();
        let r = call(
            &hub,
            "bot",
            "request_login",
            &json!({"site":"https://www.GitHub.com/login","reason":"Sign in to open the PR"}),
        )
        .await
        .unwrap();
        let id = r["requestId"].as_str().unwrap();
        let done = finish(&hub, &json!({"entryId":id,"username":"kevin","value":"hunter2-private"})).await.unwrap();
        assert_eq!(done["entry"]["data"]["connectionRequest"]["status"], "ready");
        let listed = call(&hub, "bot", "list_logins", &json!({})).await.unwrap();
        assert_eq!(listed["items"][0]["site"], "github.com");
        assert_eq!(listed["items"][0]["username"], "kevin");
        assert!(!listed.to_string().contains("hunter2-private"));
        assert!(!hub.store.kv_read("logins").unwrap().unwrap().contains("hunter2-private"));
        let history = hub.store.history("bot", i64::MAX, 100).unwrap();
        let history = serde_json::to_string(&history).unwrap();
        assert!(history.contains("type_login") && !history.contains("hunter2-private"));
        // The chat shows the note as written; a resend of it reads the tagged note the bot heard.
        let ack = hub.store.entry(&format!("connection-ack-{id}")).unwrap();
        let told = NoteKind::Login.element().data(ack.data["text"].as_str().unwrap()).to_string();
        assert_eq!(ack.data[crate::chat::prompt::TOLD], told);
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cancellation_rejects_later_secret_submission() {
        let (hub, dir) = fixture();
        let r = call(
            &hub,
            "bot",
            "request_secret",
            &json!({"connectorId":"fixture","field":"API_KEY","location":"env","reason":"Test"}),
        )
        .await
        .unwrap();
        let id = &r["requestId"];
        finish(&hub, &json!({"entryId":id,"cancel":true})).await.unwrap();
        assert!(finish(&hub, &json!({"entryId":id,"value":"test-private-key"})).await.is_err());
        assert!(connectors(&hub.store).unwrap()[0].env.is_empty());
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn failed_verification_does_not_enable_connector_or_resume() {
        let (hub, dir) = fixture();
        let r = call(
            &hub,
            "bot",
            "request_secret",
            &json!({"connectorId":"fixture","field":"API_KEY","location":"env","reason":"Test"}),
        )
        .await
        .unwrap();
        let id = r["requestId"].as_str().unwrap();
        assert!(finish(&hub, &json!({"entryId":id,"value":"wrong"})).await.is_err());
        assert_eq!(hub.store.entry(id).unwrap().data["connectionRequest"]["status"], "pending");
        assert_eq!(hub.store.bot("bot").unwrap().unwrap().config.connectors.len(), 0);
        assert!(hub.store.entry(&format!("connection-ack-{id}")).is_none());
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn custom_connector_requests_never_take_header_values_from_a_bot() {
        let (hub, dir) = fixture();
        let error = call(
            &hub,
            "bot",
            "request_custom_connector",
            &json!({
                "name": "Mine", "url": "https://example.com/mcp", "reason": "Need it",
                "headers": {"Authorization": "Bearer private"}
            }),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("not accepted from a bot"), "{error}");
        assert!(connectors(&hub.store).unwrap().iter().all(|c| c.name != "Mine"));
        let nested = json!({
            "name": "Mine", "url": "https://example.com/mcp", "reason": "Need it",
            "options": {"apiKey": "nested-private"}
        });
        assert!(call(&hub, "bot", "request_custom_connector", &nested).await.is_err());
        let request = call(
            &hub,
            "bot",
            "request_custom_connector",
            &json!({
                "name": "Mine", "url": "https://example.com/mcp", "auth": "header",
                "headerNames": ["X-Api-Key"], "reason": "Need access"
            }),
        )
        .await
        .unwrap();
        let error =
            finish(&hub, &json!({"entryId":request["requestId"],"headers":{"Authorization":"Bearer wrong-field"}}))
                .await
                .unwrap_err();
        assert!(error.to_string().contains("match the requested header names"));
        assert!(connectors(&hub.store).unwrap().iter().all(|c| c.name != "Mine"));
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn custom_connector_header_auth_installs_without_oauth_and_hides_values() {
        use axum::{Json, Router, routing};
        let app = Router::new().route(
            "/mcp",
            routing::post(|Json(body): Json<Value>| async move {
                let id = body["id"].clone();
                let result = match body["method"].as_str() {
                    Some("initialize") => {
                        json!({"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"t","version":"1"}})
                    }
                    Some("tools/list") => json!({"tools":[{"name":"ping"}]}),
                    _ => json!({}),
                };
                Json(json!({"jsonrpc":"2.0","id":id,"result":result}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (hub, dir) = fixture();
        let r = call(
            &hub,
            "bot",
            "request_custom_connector",
            &json!({
                "name": "Header server", "url": format!("http://{address}/mcp"),
                "auth": "header", "headerNames": ["Authorization"], "reason": "Need it"
            }),
        )
        .await
        .unwrap();
        let id = r["requestId"].as_str().unwrap();
        let done = finish(&hub, &json!({"entryId": id, "headers": {"Authorization": "Bearer private"}})).await.unwrap();
        assert_eq!(done["entry"]["data"]["connectionRequest"]["status"], "ready");
        assert!(!done.to_string().contains("private"));
        let installed = connectors(&hub.store).unwrap().into_iter().find(|c| c.name == "Header server").unwrap();
        assert!(installed.oauth.is_none(), "header auth must not become an OAuth lock");
        assert_eq!(installed.headers["Authorization"], "Bearer private");
        assert!(hub.store.bot("bot").unwrap().unwrap().config.connectors.contains(&installed.id));
        assert!(!hub.store.kv_get("connectors").unwrap().contains("private"));
        server.abort();
        let _ = server.await;
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
