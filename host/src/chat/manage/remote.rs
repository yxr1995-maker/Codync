//! Cross-computer team management over Codync Network (`Request::Manage` / `Response::Manage`).
//!
//! Every remote write stays synchronous (never queued offline), omits secrets and chat transcripts, enforces minimal
//! safe connectors by default (blocking `1password` and any credential-bearing connector), hardcodes forbidding lead
//! bot deletion and self-deletion, and requires target-host owner approval (`PermissionCard`) under network ceilings or
//! always for `delete_bot`.

use super::{
    APPROVAL_TIMEOUT, FIELDS, MAX_CARD_DETAIL, MAX_CONNECTORS, MAX_SKILLS, Manager, Refused, agent_bot, approve,
    check_created, check_model_options, describe_with_avatar, is_member, model_after, notice, optional_reason,
    parse_bool_opt, parse_id_list, routines, save_routines, setup, setup_patch, text, writes,
};
use crate::agent::bot::Cmd;
use crate::chat::own_action::OwnAction;
use crate::hub::Hub;
use crate::network::{ManageTarget, Slot};
use crate::store::{AVATAR_COLORS, AVATAR_SHAPES, BotConfig};
use anyhow::{Context, Result, anyhow, bail};
use codync_network::{ManageCaller, ManageRequest};
use serde_json::{Map, Value, json};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Extra time on top of [`APPROVAL_TIMEOUT`] for network round-trip, staying inside `mcp.rs`'s 300 s HTTP timeout.
const REMOTE_CALL_TIMEOUT: Duration = Duration::from_secs(285);
const READ_CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Connector ids or substrings that MUST NEVER be auto-attached or explicitly attached cross-computer.
const SENSITIVE_CONNECTOR_PATTERNS: [&str; 13] = [
    "1password",
    "onepassword",
    "one-password",
    "keychain",
    "bitwarden",
    "lastpass",
    "dashlane",
    "keepass",
    "vault",
    "credential",
    "secret",
    "password",
    "composio",
];

pub(super) fn is_sensitive_connector_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    SENSITIVE_CONNECTOR_PATTERNS.iter().any(|pat| lower.contains(pat))
}

/// Validates explicitly requested connectors on the target host: rejects sensitive names, unknown connectors,
/// and any installed connector that stores credentials (`env`, `headers`, or `oauth`).
pub(super) fn check_remote_connectors(store: &crate::store::Store, ids: &[String]) -> Result<()> {
    for id in ids {
        if is_sensitive_connector_id(id) {
            bail!("connector '{id}' is blocked for cross-computer bot creation");
        }
    }
    if ids.is_empty() {
        return Ok(());
    }
    if !crate::market::connectors_saved(store)? {
        bail!("connector '{}' is not installed on the target host", ids[0]);
    }
    let installed = crate::market::connectors(store)?;
    for id in ids {
        let found = installed
            .iter()
            .find(|c| c.id == *id)
            .ok_or_else(|| anyhow!("connector '{id}' is not installed on the target host"))?;
        if !found.env.is_empty() || !found.headers.is_empty() || found.oauth.is_some() {
            bail!("connector '{id}' holds credentials and cannot be attached cross-computer");
        }
    }
    Ok(())
}

/// Validates explicitly requested skills on the target host: must exist and not be private to another bot.
pub(super) fn check_remote_skills(store: &crate::store::Store, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let installed = crate::market::skills(store);
    for id in ids {
        if !installed.iter().any(|s| s.id == *id && s.written_by.is_none()) {
            bail!("skill '{id}' is not installed on the target host");
        }
    }
    Ok(())
}

/// Picks an active visible non-group non-thread bot on the target host to host the owner approval card.
fn approver_bot(hub: &Hub) -> Result<BotConfig> {
    let candidates: Vec<BotConfig> = hub
        .store
        .bots()?
        .into_iter()
        .filter(|row| is_member(row) && hub.has_actor(&row.config.id))
        .map(|row| row.config)
        .collect();
    candidates
        .iter()
        .find(|cfg| cfg.lead)
        .or_else(|| candidates.iter().find(|cfg| !cfg.hidden))
        .or_else(|| candidates.first())
        .cloned()
        .ok_or_else(|| anyhow!("no active bot on target host to present owner approval"))
}

/// Presents an owner confirmation `PermissionCard` on the target host and waits for Allow or Deny.
async fn approve_remote(
    hub: &Hub,
    approver: &BotConfig,
    title: String,
    detail: String,
    deadline: Instant,
) -> Result<()> {
    if detail.encode_utf16().count() > MAX_CARD_DETAIL {
        bail!(
            "this change is too long for the target host owner's approval card (at most {MAX_CARD_DETAIL} characters): \
             shorten the instructions or routines, or make it in smaller changes"
        );
    }
    let (reply, answer) = oneshot::channel();
    hub.send_cmd(&approver.id, Cmd::Approve { title, detail, reply, allow_idle: true })?;
    let why = match tokio::time::timeout_at(deadline, answer).await {
        Ok(Ok(true)) => return Ok(()),
        Ok(_) => "the target host owner didn't allow this change; nothing changed",
        Err(_) => "the target host owner didn't answer the approval card in time; nothing changed",
    };
    Err(Refused::error("denied", why.to_owned()))
}

fn sender_handle(hub: &Hub, bot_id: &str) -> Result<String> {
    let handle = hub.network.handle_of(bot_id).context("hidden bots cannot manage remote hosts")?;
    if handle.eq_ignore_ascii_case(crate::network::CLIENT_HANDLE)
        || handle.eq_ignore_ascii_case(crate::chat::team::assistant::HANDLE)
    {
        bail!("reserved handle '{handle}' cannot manage remote hosts");
    }
    Ok(handle)
}

fn copy_opt(src: &Value, dst: &mut Map<String, Value>, key: &str) {
    if let Some(val) = src.get(key).filter(|v| !v.is_null()) {
        dst.insert(key.into(), val.clone());
    }
}

fn avatar_wire_value(change: &crate::icons::AvatarChange) -> Value {
    match change {
        crate::icons::AvatarChange::Set { png } => Value::String(crate::icons::png_data_url(png)),
        crate::icons::AvatarChange::Remove => Value::String(String::new()),
    }
}

fn sanitize_create_args(args: &Value) -> Value {
    let mut out = Map::new();
    for key in [
        "name",
        "instructions",
        "agent",
        "model",
        "modelOptions",
        "fallbacks",
        "avatarColor",
        "avatarShape",
        "avatarImage",
        "folder",
        "routines",
        "computer",
        "skills",
        "connectors",
    ] {
        copy_opt(args, &mut out, key);
    }
    Value::Object(out)
}

fn sanitize_update_args(args: &Value) -> Value {
    let mut out = Map::new();
    for key in [
        "botId",
        "name",
        "instructions",
        "model",
        "modelOptions",
        "fallbacks",
        "avatarColor",
        "avatarShape",
        "avatarImage",
        "hidden",
        "routines",
    ] {
        copy_opt(args, &mut out, key);
    }
    Value::Object(out)
}

/// Checks remote routine drafts syntactically on the caller without touching the caller's routine store or disk.
fn remote_routines_preview(args: &Value) -> Result<(Vec<Value>, Vec<String>)> {
    let list = match &args["routines"] {
        Value::Null => return Ok((vec![], vec![])),
        Value::Array(list) if list.len() <= super::MAX_ROUTINES => list.clone(),
        _ => bail!("routines must be a list of at most {}", super::MAX_ROUTINES),
    };
    let lines = list
        .iter()
        .map(|r| {
            let routine = crate::routines::Routines::check_remote(r)?;
            let when: Vec<String> = routine.triggers.iter().map(crate::routines::Trigger::description).collect();
            let folder = match &routine.folder {
                crate::routines::Folder::Keep => String::new(),
                crate::routines::Folder::Bots => " in the bot's folder".to_owned(),
                crate::routines::Folder::Path(path) => format!(" in {path}"),
            };
            Ok(format!("• {} ({}){folder}: {}", routine.name, when.join("; "), routine.instruction))
        })
        .collect::<Result<_>>()?;
    Ok((list, lines))
}

/// Calls a connected peer's `manage` handler from a managing bot on this computer.
pub(super) async fn call_remote(
    hub: &Arc<Hub>,
    manager: &Manager,
    slot: &Slot,
    computer: &str,
    name: &str,
    args: &Value,
) -> Result<Value> {
    if !(manager.caller.manage_team && manager.bot.manage_team) {
        bail!("this bot may not manage the team: the user turns that on in its settings");
    }
    let from = sender_handle(hub, &manager.bot.id)?;
    match name {
        "list_team" => {
            let mut res = slot.node.manage_call(computer, &from, json!({"op": "list_team"}), READ_CALL_TIMEOUT).await?;
            res["targetHost"] = computer.into();
            Ok(res)
        }
        "create_bot" => {
            let deadline = Instant::now() + APPROVAL_TIMEOUT;
            let mut fields = setup_patch(args, &[])?;
            if !fields.contains_key("name") {
                bail!("name is required");
            }
            if let Some(agent) = text(args, "agent")? {
                fields.insert("backend".into(), agent.into());
            }
            if let Some(folder) = text(args, "folder")? {
                if !folder.is_empty() && !std::path::Path::new(&folder).is_absolute() {
                    bail!("folder must be an absolute path");
                }
                fields.insert("cwd".into(), folder.into());
            }
            let computer_access = parse_bool_opt(args, "computer")?.unwrap_or(false);
            if computer_access && !manager.bot.computer {
                bail!("cannot enable computer access: this bot does not have computer access");
            }
            if computer_access {
                fields.insert("computer".into(), true.into());
            }
            if let Some(connectors) = parse_id_list(args, "connectors", MAX_CONNECTORS)? {
                for id in &connectors {
                    if is_sensitive_connector_id(id) {
                        bail!("connector '{id}' is blocked for cross-computer bot creation");
                    }
                }
            }
            let avatar_change = if args.as_object().is_some_and(|o| o.contains_key("avatarImage")) {
                match crate::icons::parse_avatar_image(&args["avatarImage"], false).await? {
                    Some(change @ crate::icons::AvatarChange::Set { .. }) => Some(change),
                    Some(crate::icons::AvatarChange::Remove) | None => None,
                }
            } else {
                None
            };
            let _ = parse_id_list(args, "skills", MAX_SKILLS)?;
            let (_, lines) = remote_routines_preview(args)?;
            let bot_name = fields.get("name").and_then(Value::as_str).unwrap_or("bot").to_owned();
            let detail = format!(
                "Target host: {computer}\n{}",
                describe_with_avatar(&hub.store, &fields, &lines, avatar_change.as_ref())
            );
            approve(
                hub,
                &manager.caller,
                OwnAction::Team,
                format!("Create bot {bot_name} on {computer}"),
                detail,
                deadline,
            )
            .await?;
            let mut sanitized = sanitize_create_args(args);
            match &avatar_change {
                Some(change) => sanitized["avatarImage"] = avatar_wire_value(change),
                None => {
                    if let Some(obj) = sanitized.as_object_mut() {
                        obj.remove("avatarImage");
                    }
                }
            }
            let payload = json!({
                "op": "create_bot",
                "args": sanitized,
            });
            let mut res = slot.node.manage_call(computer, &from, payload, REMOTE_CALL_TIMEOUT).await?;
            res["targetHost"] = computer.into();
            let created_name = res["bot"]["name"].as_str().unwrap_or(&bot_name);
            notice(hub, &manager.caller.id, &format!("Created bot {created_name} on {computer}"));
            Ok(res)
        }
        "update_bot" => {
            let deadline = Instant::now() + APPROVAL_TIMEOUT;
            let bot_id = text(args, "botId")?.filter(|s| !s.is_empty()).context("botId is required")?;
            let mut fields = setup_patch(args, &[])?;
            if !args["hidden"].is_null() {
                fields
                    .insert("hidden".into(), args["hidden"].as_bool().context("hidden must be true or false")?.into());
            }
            let avatar_change = if args.as_object().is_some_and(|o| o.contains_key("avatarImage")) {
                crate::icons::parse_avatar_image(&args["avatarImage"], true).await?
            } else {
                None
            };
            let (routine_list, lines) = remote_routines_preview(args)?;
            if fields.is_empty() && routine_list.is_empty() && avatar_change.is_none() {
                bail!("nothing to change");
            }
            let detail = format!(
                "Target host: {computer}\nBot ID: {bot_id}\n{}",
                describe_with_avatar(&hub.store, &fields, &lines, avatar_change.as_ref())
            );
            approve(
                hub,
                &manager.caller,
                OwnAction::Team,
                format!("Change bot {bot_id} on {computer}"),
                detail,
                deadline,
            )
            .await?;
            let mut sanitized = sanitize_update_args(args);
            if let Some(change) = &avatar_change {
                sanitized["avatarImage"] = avatar_wire_value(change);
            }
            let payload = json!({
                "op": "update_bot",
                "args": sanitized,
            });
            let mut res = slot.node.manage_call(computer, &from, payload, REMOTE_CALL_TIMEOUT).await?;
            res["targetHost"] = computer.into();
            let target_name = res["bot"]["name"].as_str().unwrap_or(&bot_id);
            notice(hub, &manager.caller.id, &format!("Updated {target_name} on {computer}"));
            Ok(res)
        }
        "delete_bot" => {
            let deadline = Instant::now() + APPROVAL_TIMEOUT;
            let bot_id = text(args, "botId")?.filter(|s| !s.is_empty()).context("botId is required")?;
            let reason = optional_reason(args)?;
            let mut detail = format!("Target host: {computer}\nBot ID: {bot_id}");
            if let Some(r) = &reason {
                let _ = write!(detail, "\nReason: {r}");
            }
            approve(
                hub,
                &manager.caller,
                OwnAction::Team,
                format!("Delete bot {bot_id} on {computer}"),
                detail,
                deadline,
            )
            .await?;
            let payload = json!({
                "op": "delete_bot",
                "callerBotId": manager.bot.id,
                "botId": bot_id,
                "reason": reason,
            });
            let mut res = slot.node.manage_call(computer, &from, payload, REMOTE_CALL_TIMEOUT).await?;
            res["targetHost"] = computer.into();
            let deleted_name = res["name"].as_str().unwrap_or(&bot_id);
            notice(hub, &manager.caller.id, &format!("Deleted bot {deleted_name} on {computer}"));
            Ok(res)
        }
        _ => bail!("unknown manage tool: {name}"),
    }
}

/// Translates Desktop `fallbacks` (`backend` or `agent`) into manage RPC wire format (`[{agent, model}]`).
fn client_fallbacks(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    let mapped: Vec<Value> = items
        .iter()
        .filter_map(|item| {
            let agent =
                item["agent"].as_str().or_else(|| item["backend"].as_str()).map(str::trim).filter(|s| !s.is_empty())?;
            let model = item["model"].as_str().map(str::trim).filter(|s| !s.is_empty());
            Some(json!({"agent": agent, "model": model}))
        })
        .collect();
    Some(Value::Array(mapped))
}

/// Routes a Desktop/client `createBot` call when `targetHost` resolves to a remote Codync Network node.
/// Returns `Ok(None)` when `targetHost` points to this computer so caller handles it locally.
pub async fn remote_create_from_client(hub: &Arc<Hub>, target_host: &str, body: &Value) -> Result<Option<Value>> {
    let (slot, computer) = match hub.network.manage_target(target_host)? {
        ManageTarget::Here => return Ok(None),
        ManageTarget::There { slot, computer } => (slot, computer),
    };
    let mut args = Map::new();
    if let Some(name) = body["name"].as_str() {
        args.insert("name".into(), name.into());
    }
    if let Some(desc) = body["description"].as_str().or_else(|| body["instructions"].as_str()) {
        args.insert("instructions".into(), desc.into());
    }
    if let Some(agent) = body["backend"].as_str().or_else(|| body["agent"].as_str()).filter(|s| !s.is_empty()) {
        args.insert("agent".into(), agent.into());
    }
    if let Some(fallbacks) = body.get("fallbacks").and_then(client_fallbacks) {
        args.insert("fallbacks".into(), fallbacks);
    }
    for (from_key, to_key) in [
        ("model", "model"),
        ("modelOptions", "modelOptions"),
        ("avatarColor", "avatarColor"),
        ("avatarShape", "avatarShape"),
        ("cwd", "folder"),
    ] {
        if let Some(val) = body.get(from_key).filter(|v| !v.is_null()) {
            args.insert(to_key.into(), val.clone());
        }
    }
    if body.as_object().is_some_and(|o| o.contains_key("avatarImage"))
        && let Some(change @ crate::icons::AvatarChange::Set { .. }) =
            crate::icons::parse_avatar_image(&body["avatarImage"], false).await?
    {
        args.insert("avatarImage".into(), avatar_wire_value(&change));
    }
    // Cross-computer client creation enforces minimal safe connectors set (never copies local 1password/credentials)
    // and safe defaults (`skills: []`, `computer: false`).
    args.insert("connectors".into(), json!([]));
    args.insert("skills".into(), json!([]));
    args.insert("computer".into(), json!(false));

    let payload = json!({
        "op": "create_bot",
        "args": Value::Object(args),
    });
    let res = slot.node.manage_call_client(&computer, payload, REMOTE_CALL_TIMEOUT).await?;
    Ok(Some(json!({"bot": res["bot"], "avatarImage": res["bot"]["avatarImage"], "targetHost": computer})))
}

/// Lists bots on a remote Codync Network node for Desktop client inspection/editing.
/// Returns `Ok(None)` when `targetHost` resolves to this computer.
pub async fn remote_list_from_client(hub: &Arc<Hub>, target_host: &str) -> Result<Option<Value>> {
    let (slot, computer) = match hub.network.manage_target(target_host)? {
        ManageTarget::Here => return Ok(None),
        ManageTarget::There { slot, computer } => (slot, computer),
    };
    let payload = json!({"op": "list_team"});
    let res = slot.node.manage_call_client(&computer, payload, REMOTE_CALL_TIMEOUT).await?;
    Ok(Some(json!({"bots": res["bots"], "targetHost": computer})))
}

/// Routes a Desktop/client `updateBot` / `updateRemoteBot` call when `targetHost` resolves to a remote node.
/// Returns `Ok(None)` when `targetHost` resolves to this computer.
pub async fn remote_update_from_client(hub: &Arc<Hub>, target_host: &str, body: &Value) -> Result<Option<Value>> {
    let (slot, computer) = match hub.network.manage_target(target_host)? {
        ManageTarget::Here => return Ok(None),
        ManageTarget::There { slot, computer } => (slot, computer),
    };
    let bot_id = body["botId"]
        .as_str()
        .or_else(|| body["id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("botId is required")?;
    let mut args = Map::new();
    args.insert("botId".into(), bot_id.into());
    if let Some(name) = body["name"].as_str() {
        args.insert("name".into(), name.into());
    }
    if let Some(desc) = body["description"].as_str().or_else(|| body["instructions"].as_str()) {
        args.insert("instructions".into(), desc.into());
    }
    match body.get("model") {
        // Explicit `null` clears the bot's pinned model back to the agent's default.
        Some(Value::Null) => {
            args.insert("model".into(), "".into());
        }
        Some(Value::String(s)) => {
            args.insert("model".into(), s.clone().into());
        }
        _ => {}
    }
    if let Some(fallbacks) = body.get("fallbacks").and_then(client_fallbacks) {
        args.insert("fallbacks".into(), fallbacks);
    }
    for key in ["modelOptions", "avatarColor", "avatarShape", "hidden", "routines"] {
        if let Some(val) = body.get(key).filter(|v| !v.is_null()) {
            args.insert(key.into(), val.clone());
        }
    }
    if body.as_object().is_some_and(|o| o.contains_key("avatarImage"))
        && let Some(change) = crate::icons::parse_avatar_image(&body["avatarImage"], true).await?
    {
        args.insert("avatarImage".into(), avatar_wire_value(&change));
    }
    let payload = json!({
        "op": "update_bot",
        "args": sanitize_update_args(&Value::Object(args)),
    });
    let res = slot.node.manage_call_client(&computer, payload, REMOTE_CALL_TIMEOUT).await?;
    Ok(Some(json!({
        "bot": res["bot"],
        "avatarImage": res["bot"]["avatarImage"],
        "handle": res["handle"],
        "routines": res["routines"],
        "targetHost": computer,
    })))
}

/// Routes a Desktop/client `deleteBot` / `deleteRemoteBot` call when `targetHost` resolves to a remote node.
/// Returns `Ok(None)` when `targetHost` resolves to this computer.
pub async fn remote_delete_from_client(hub: &Arc<Hub>, target_host: &str, body: &Value) -> Result<Option<Value>> {
    let (slot, computer) = match hub.network.manage_target(target_host)? {
        ManageTarget::Here => return Ok(None),
        ManageTarget::There { slot, computer } => (slot, computer),
    };
    let bot_id = body["botId"]
        .as_str()
        .or_else(|| body["id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("botId is required")?;
    let reason = body["reason"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let payload = json!({
        "op": "delete_bot",
        "botId": bot_id,
        "reason": reason,
    });
    let res = slot.node.manage_call_client(&computer, payload, REMOTE_CALL_TIMEOUT).await?;
    Ok(Some(json!({
        "deleted": res["deleted"],
        "botId": res["botId"],
        "handle": res["handle"],
        "name": res["name"],
        "targetHost": computer,
    })))
}

/// Handles an incoming `Request::Manage` RPC on the target host.
pub async fn handle_remote(hub: &Arc<Hub>, req: ManageRequest) -> Result<Value> {
    let op = req.payload["op"].as_str().context("missing manage op")?;
    match req.caller {
        ManageCaller::Client => {
            if req.from_agent != crate::network::CLIENT_HANDLE {
                bail!("invalid client manage sender '{}'", req.from_agent);
            }
            if !matches!(op, "list_team" | "create_bot" | "update_bot" | "delete_bot") {
                bail!("unsupported client manage op: {op}");
            }
        }
        ManageCaller::Agent => {
            if req.from_agent.eq_ignore_ascii_case(crate::network::CLIENT_HANDLE)
                || req.from_agent.eq_ignore_ascii_case(crate::chat::team::assistant::HANDLE)
            {
                bail!("reserved sender '{}' cannot manage remote bots", req.from_agent);
            }
            if !req.can_manage {
                bail!("{}@{} is not authorized to manage bots", req.from_agent, req.computer);
            }
        }
    }
    match op {
        "list_team" => handle_remote_list(hub),
        "create_bot" => handle_remote_create(hub, &req).await,
        "update_bot" => handle_remote_update(hub, &req).await,
        "delete_bot" => handle_remote_delete(hub, &req).await,
        other => bail!("unsupported remote manage op: {other}"),
    }
}

/// Resolves a remote manage target bot by UUID or network handle.
fn resolve_remote_bot(hub: &Hub, id_or_handle: &str) -> Result<BotConfig> {
    if let Ok(bot) = agent_bot(hub, id_or_handle) {
        return Ok(bot);
    }
    if let Some(id) = hub.network.bot_for(id_or_handle) {
        return agent_bot(hub, &id);
    }
    Err(anyhow!("unknown bot"))
}

fn handle_remote_list(hub: &Arc<Hub>) -> Result<Value> {
    let bots: Vec<Value> = hub
        .store
        .bots()?
        .into_iter()
        .filter(is_member)
        .map(|b| {
            let mut s = setup(hub, &b.config);
            s["handle"] = hub.network.handle_of(&b.config.id).into();
            s["you"] = false.into();
            s["lead"] = b.config.lead.into();
            s
        })
        .collect();
    Ok(json!({"bots": bots}))
}

fn origin_label(req: &ManageRequest) -> String {
    match req.caller {
        ManageCaller::Client => format!("Codync Desktop@{}", req.computer),
        ManageCaller::Agent => format!("{}@{}", req.from_agent, req.computer),
    }
}

async fn handle_remote_create(hub: &Arc<Hub>, req: &ManageRequest) -> Result<Value> {
    let deadline = Instant::now() + APPROVAL_TIMEOUT;
    let approver = approver_bot(hub)?;
    check_created(&hub.store, &approver)?;
    let args = &req.payload["args"];
    let mut fields = setup_patch(args, &[])?;
    if !fields.contains_key("name") {
        bail!("name is required");
    }
    for (key, all) in [("avatarColor", &AVATAR_COLORS[..]), ("avatarShape", &AVATAR_SHAPES[..])] {
        if !fields.contains_key(key) {
            fields.insert(key.into(), all[getrandom::u32()? as usize % all.len()].into());
        }
    }
    if let Some(agent) = text(args, "agent")? {
        fields.insert("backend".into(), agent.into());
    }
    if let Some(folder) = text(args, "folder")? {
        if !folder.is_empty() && !std::path::Path::new(&folder).is_absolute() {
            bail!("folder must be an absolute path");
        }
        fields.insert("cwd".into(), folder.into());
    }
    let computer_access = parse_bool_opt(args, "computer")?.unwrap_or(false);
    // Cross-computer default: empty minimal safe connectors set (never auto-attaches 1password / credentials).
    let connectors = parse_id_list(args, "connectors", MAX_CONNECTORS)?.unwrap_or_default();
    check_remote_connectors(&hub.store, &connectors)?;
    let skills = parse_id_list(args, "skills", MAX_SKILLS)?.unwrap_or_default();
    check_remote_skills(&hub.store, &skills)?;
    let avatar_change = if args.as_object().is_some_and(|o| o.contains_key("avatarImage")) {
        match crate::icons::parse_avatar_image(&args["avatarImage"], false).await? {
            Some(change @ crate::icons::AvatarChange::Set { .. }) => Some(change),
            Some(crate::icons::AvatarChange::Remove) | None => None,
        }
    } else {
        None
    };
    let (routines, lines) = routines(hub, "", args, &approver)?;

    fields.insert("mode".into(), codync_agent::modes::AUTO.into());
    fields.insert("manageTeam".into(), false.into());
    if computer_access {
        fields.insert("computer".into(), true.into());
    }
    let mut body = Value::Object(fields.clone());
    body["connectors"] = json!(connectors);
    body["skills"] = json!(skills);
    body["computer"] = json!(computer_access);
    body["createdBy"] = format!("{}@{}", req.from_agent, req.computer).into();

    let cfg = crate::agent::new_bot::with_defaults(hub, body).await?;
    crate::hub::validate(&cfg)?;
    check_model_options(hub, &cfg.backend, cfg.login_profile.as_deref(), cfg.model.as_deref(), &fields, deadline)
        .await?;
    fields.insert("backend".into(), cfg.backend.clone().into());

    let name = cfg.name.clone();
    let seen = writes::roster(&hub.store)?;
    if req.access.is_ceiling() || !hub.ceilings.approves_by_itself(&approver) || computer_access {
        let mut detail = format!(
            "Requested by: {}\n{}",
            origin_label(req),
            describe_with_avatar(&hub.store, &fields, &lines, avatar_change.as_ref())
        );
        if computer_access {
            detail.push_str("\nComputer access: true");
        }
        approve_remote(hub, &approver, format!("Remote create bot {name}"), detail, deadline).await?;
    }

    let who = origin_label(req);
    let actor = format!("remote:{}@{}", req.from_agent, req.computer);
    let (created_id, saved) = {
        let hub = hub.clone();
        let approver_check = approver.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let mut writing = hub.team_writes.lock();
            let created = hub.create_bot_if(cfg, |_, _| {
                writing.check_roster(&writes::roster(&hub.store)?, &seen, &actor)?;
                check_created(&hub.store, &approver_check)
            })?;
            let id = created["id"].as_str().context("the new bot has no id")?.to_owned();
            let saved = save_routines(&hub, &id, &routines);
            writing.wrote(&hub, &agent_bot(&hub, &id)?, &who, &actor, None);
            Ok((id, saved))
        })
        .await??
    };
    if let Some(change) = avatar_change {
        crate::icons::apply_avatar_change(hub, &format!("bot:{created_id}"), change).await?;
    }
    notice(hub, &approver.id, &format!("Created bot {name} (requested by {})", origin_label(req)));
    Ok(json!({"bot": setup(hub, &agent_bot(hub, &created_id)?), "routines": saved}))
}

async fn handle_remote_update(hub: &Arc<Hub>, req: &ManageRequest) -> Result<Value> {
    let deadline = Instant::now() + APPROVAL_TIMEOUT;
    let args = &req.payload["args"];
    let raw_id = text(args, "botId")?.filter(|s| !s.is_empty()).context("botId is required")?;
    let target = resolve_remote_bot(hub, &raw_id)?;
    let id = target.id.clone();
    let mut fields = setup_patch(args, &target.fallbacks)?;
    if !args["hidden"].is_null() {
        fields.insert("hidden".into(), args["hidden"].as_bool().context("hidden must be true or false")?.into());
    }
    let avatar_change = if args.as_object().is_some_and(|o| o.contains_key("avatarImage")) {
        crate::icons::parse_avatar_image(&args["avatarImage"], true).await?
    } else {
        None
    };
    let approver = approver_bot(hub)?;
    let (routines, lines) = routines(hub, &id, args, &approver)?;
    if fields.is_empty() && routines.is_empty() && avatar_change.is_none() {
        bail!("nothing to change");
    }
    let model = model_after(&fields, target.model.as_deref());
    check_model_options(hub, &target.backend, target.login_profile.as_deref(), model, &fields, deadline).await?;
    let seen = writes::Seen::of(hub, &target);
    if req.access.is_ceiling() || !hub.ceilings.approves_by_itself(&approver) {
        let detail = format!(
            "Requested by: {}\n{}",
            origin_label(req),
            describe_with_avatar(&hub.store, &fields, &lines, avatar_change.as_ref())
        );
        approve_remote(hub, &approver, format!("Remote change bot {}", target.name), detail, deadline).await?;
    }

    let mut changed: Vec<String> =
        FIELDS.iter().filter(|(key, _)| fields.contains_key(*key)).map(|(_, label)| label.to_lowercase()).collect();
    let who = origin_label(req);
    let actor = format!("remote:{}@{}", req.from_agent, req.computer);
    let saved = {
        let (hub, id, name, who) = (hub.clone(), id.clone(), target.name.clone(), who.clone());
        tokio::task::spawn_blocking(move || -> Result<_> {
            let mut writing = hub.team_writes.lock();
            let from = writing.check(&hub, &agent_bot(&hub, &id)?, &name, &seen, &actor)?;
            if !fields.is_empty() {
                let mut patch = Value::Object(fields);
                patch["id"] = id.clone().into();
                hub.update_bot_if(&patch, |row| writing.check_fields(&row.config, &name, &seen, &actor))?;
            }
            let saved = save_routines(&hub, &id, &routines);
            writing.wrote(&hub, &agent_bot(&hub, &id)?, &who, &actor, Some(from));
            Ok(saved)
        })
        .await??
    };
    if let Some(change) = avatar_change {
        crate::icons::apply_avatar_change(hub, &format!("bot:{id}"), change).await?;
        changed.push("avatar image".into());
    }
    if saved.iter().any(|r| r["error"].is_null()) {
        changed.push("routines".into());
    }
    if !changed.is_empty() {
        notice(hub, &approver.id, &format!("Updated {} ({}) [from {}]", target.name, changed.join(", "), who));
    }
    Ok(json!({"bot": setup(hub, &agent_bot(hub, &id)?), "handle": hub.network.handle_of(&id), "routines": saved}))
}

async fn handle_remote_delete(hub: &Arc<Hub>, req: &ManageRequest) -> Result<Value> {
    let deadline = Instant::now() + APPROVAL_TIMEOUT;
    let raw_id = text(&req.payload, "botId")?.filter(|s| !s.is_empty()).context("botId is required")?;
    let reason = optional_reason(&req.payload)?;
    let target = resolve_remote_bot(hub, &raw_id)?;
    let id = target.id.clone();
    if target.lead {
        bail!("cannot delete the lead bot");
    }
    if let Some(caller_id) = req.payload["callerBotId"].as_str()
        && caller_id == id
        && hub.network.my_name().is_some_and(|me| me.eq_ignore_ascii_case(&req.computer))
    {
        bail!("cannot delete yourself");
    }

    let seen = writes::Seen::of(hub, &target);
    let approver = approver_bot(hub)?;
    let mut detail = format!("Requested by: {}\nBot: {} ({})", origin_label(req), target.name, target.id);
    if let Some(r) = &reason {
        let _ = write!(detail, "\nReason: {r}");
    }
    // Cross-computer deletion ALWAYS requires explicit owner approval on the target host.
    approve_remote(hub, &approver, format!("Remote delete bot {}", target.name), detail, deadline).await?;

    let actor = format!("remote:{}@{}", req.from_agent, req.computer);
    let target_name = target.name.clone();
    {
        let (hub, id, name) = (hub.clone(), id.clone(), target_name.clone());
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut writing = hub.team_writes.lock();
            let current = agent_bot(&hub, &id)?;
            if current.lead {
                bail!("cannot delete the lead bot");
            }
            let _from = writing.check(&hub, &current, &name, &seen, &actor)?;
            hub.delete_bot(&id)?;
            writing.forgot(&id);
            Ok(())
        })
        .await??;
    }
    if approver.id != id {
        let suffix = reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default();
        notice(hub, &approver.id, &format!("Deleted bot {target_name}{suffix} [requested by {}]", origin_label(req)));
    }
    Ok(json!({"deleted": true, "botId": id, "handle": hub.network.handle_of(&id), "name": target_name}))
}
