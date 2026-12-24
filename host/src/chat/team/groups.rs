//! Group chat tools in the `team` MCP server: `list_groups`, `create_group`, `update_group`, and `message_group`.

use super::group_admission;
use crate::chat::naming::MAX_NAME_CHARS;
use crate::chat::profile::{MAX_INSTRUCTIONS_CHARS, checked_instructions, checked_name};
use crate::hub::Hub;
use crate::network::Recipient;
use crate::store::{BotConfig, BotKind, BotRow, EntryKind, Lane};
use anyhow::{Context, Result, anyhow, bail};
use codync_network::AgentKind;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn tools() -> [Value; 4] {
    [
        json!({
            "name": "list_groups",
            "description": "List the group chats maintained on this computer, with each group's ID, name, title/description, and members (including cross-computer remote members and their computer/kind metadata when known).",
            "inputSchema": {
                "type": "object",
                "properties": {},
            },
            "annotations": {"readOnlyHint": true},
            "_meta": {"anthropic/alwaysLoad": true},
        }),
        json!({
            "name": "create_group",
            "description": "Create a group chat with local bots and/or cross-computer remote agents (IDs from list_bots, e.g. agent@computer or agent@computer.network). Cloud assistants (@cloud) and nested groups are not allowed. Optionally bind one shared local workspace folder via workspace or projects. If a group with the exact same members and workspace already exists, returns that existing group.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": format!("Non-empty group name, at most {MAX_NAME_CHARS} characters.")},
                    "members": {
                        "type": "array",
                        "minItems": 1,
                        "items": {"type": "string"},
                        "description": "Member bot IDs from list_bots (local bot IDs or remote addresses such as agent@computer or agent@computer.network).",
                    },
                    "title": {"type": "string", "description": format!("Optional group title or purpose, at most {MAX_INSTRUCTIONS_CHARS} characters.")},
                    "workspace": {"type": "string", "description": "Optional absolute path to a shared project workspace folder on this computer."},
                    "projects": {
                        "type": "array",
                        "maxItems": 1,
                        "items": {"type": "string"},
                        "description": "Optional single-item array with the shared project workspace folder (alternative to workspace).",
                    },
                },
                "required": ["name", "members"],
            },
            "annotations": {"readOnlyHint": false, "idempotentHint": false},
            "_meta": {"anthropic/alwaysLoad": true},
        }),
        json!({
            "name": "update_group",
            "description": "Update an existing group chat's name, title/description, shared workspace (via workspace or projects), or members (replace with members, or edit incrementally with addMembers and/or removeMembers). Cannot delete a group or leave it with zero members.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "groupId": {"type": "string", "description": "The group's ID from list_groups."},
                    "name": {"type": "string", "description": format!("Optional new non-empty group name, at most {MAX_NAME_CHARS} characters.")},
                    "title": {"type": "string", "description": format!("Optional new group title or purpose (empty string clears it), at most {MAX_INSTRUCTIONS_CHARS} characters.")},
                    "workspace": {"type": "string", "description": "Optional new shared project workspace folder path (empty string clears it)."},
                    "projects": {
                        "type": "array",
                        "maxItems": 1,
                        "items": {"type": "string"},
                        "description": "Optional replacement array of project workspace folders ([] clears it, [path] binds it).",
                    },
                    "members": {
                        "type": "array",
                        "minItems": 1,
                        "items": {"type": "string"},
                        "description": "Full replacement list of member bot IDs/remote addresses (cannot be combined with addMembers or removeMembers).",
                    },
                    "addMembers": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Members to add (local bot IDs or remote addresses such as agent@computer).",
                    },
                    "removeMembers": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Members to remove (must leave at least one member in the group).",
                    },
                },
                "required": ["groupId"],
            },
            "annotations": {"readOnlyHint": false, "idempotentHint": false},
            "_meta": {"anthropic/alwaysLoad": true},
        }),
        json!({
            "name": "message_group",
            "description": "Post a message directly into an existing group chat under your own identity, without leaving your current chat. Omitted mentions select the default single responder; explicit or multiple mentions select the requested members concurrently. Use `@name` (or `@name@computer`) in the message or pass `mentions` to wake specific local or cross-computer members (or `all` to ask all other members). Only available in your own 1-on-1 chat when you are a member of the group or a lead bot. Post only what you intend the group to see: your private 1-on-1 context is never shared automatically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "groupId": {"type": "string", "description": "The group's ID from list_groups."},
                    "message": {"type": "string", "description": "Self-contained message text to post into the group chat."},
                    "mentions": {
                        "type": "array",
                        "minItems": 1,
                        "items": {"type": "string"},
                        "description": "Optional member IDs, names, remote addresses (e.g. reviewer@desk), or \"all\" to wake in the group.",
                    },
                    "requestId": {"type": "string", "description": "Optional caller-scoped idempotency key; retries with the same payload replay the original admission."},
                },
                "required": ["groupId", "message"],
            },
            "annotations": {"readOnlyHint": false, "idempotentHint": false},
            "_meta": {"anthropic/alwaysLoad": true},
        }),
    ]
}

pub(super) fn list(hub: &Hub) -> Result<Value> {
    let groups: Vec<Value> = hub
        .store
        .bots()?
        .into_iter()
        .filter(|row| !row.deleted && row.config.is_group())
        .map(|row| group_json(hub, &row.config))
        .collect();
    let total = groups.len();
    Ok(json!({"groups": groups, "total": total}))
}

pub(super) fn create(hub: &Arc<Hub>, _source: &BotConfig, turn: &str, args: &Value) -> Result<Value> {
    check_write(hub, turn, "create_group")?;
    let name = checked_name(args.get("name").and_then(Value::as_str).unwrap_or_default())?.to_owned();
    let title = optional_title(args)?.unwrap_or_default();
    let raw_members = parse_string_array(args, "members", false)?;
    let members = resolve_members(hub, "", &raw_members)?;
    let projects = optional_projects(args)?.unwrap_or_default();
    let existed = crate::chat::group::with_members(&hub.store, &members, &projects)?.is_some();

    let cfg: BotConfig = serde_json::from_value(json!({
        "id": "",
        "kind": "group",
        "name": name,
        "description": title,
        "members": members,
        "projects": projects,
    }))
    .context("invalid group configuration")?;

    let created = hub.create_bot(cfg)?;
    let id = created["id"].as_str().ok_or_else(|| anyhow!("created group has no id"))?;
    let saved = hub.store.bot(id)?.filter(|r| !r.deleted && r.config.is_group()).context("created group not found")?;
    let mut out = group_json(hub, &saved.config);
    out["alreadyExisted"] = existed.into();
    if existed {
        out["note"] =
            "A group with these exact members and workspace already exists. Use update_group to edit it.".into();
    }
    Ok(out)
}

pub(super) fn update(hub: &Arc<Hub>, _source: &BotConfig, turn: &str, args: &Value) -> Result<Value> {
    check_write(hub, turn, "update_group")?;
    let group_id = args
        .get("groupId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("groupId is required"))?;
    let row = hub
        .store
        .bot(group_id)?
        .filter(|r| !r.deleted && r.config.is_group())
        .ok_or_else(|| anyhow!("unknown group: {group_id}"))?;

    let mut patch = serde_json::Map::new();
    patch.insert("id".into(), json!(group_id));

    if let Some(raw_name) = args.get("name").filter(|v| !v.is_null()) {
        let raw_name = raw_name.as_str().ok_or_else(|| anyhow!("name must be a string"))?;
        patch.insert("name".into(), json!(checked_name(raw_name)?));
    }
    if let Some(title) = optional_title(args)? {
        patch.insert("description".into(), json!(title));
    }
    if let Some(projects) = optional_projects(args)? {
        patch.insert("projects".into(), json!(projects));
    }

    let has_members = args.get("members").is_some_and(|v| !v.is_null());
    let has_add = args.get("addMembers").is_some_and(|v| !v.is_null());
    let has_remove = args.get("removeMembers").is_some_and(|v| !v.is_null());
    if has_members && (has_add || has_remove) {
        bail!("cannot combine members with addMembers or removeMembers");
    }

    if has_members {
        let raw_members = parse_string_array(args, "members", false)?;
        let next = resolve_members(hub, group_id, &raw_members)?;
        patch.insert("members".into(), json!(next));
    } else if has_add || has_remove {
        let mut next = row.config.members.clone();
        if has_remove {
            let removals = parse_string_array(args, "removeMembers", false)?;
            for raw in removals {
                let target = raw.trim();
                if target.is_empty() {
                    bail!("member bot id cannot be empty");
                }
                let canonical = resolve_removal_target(hub, target);
                let Some(pos) = next.iter().position(|existing| {
                    existing == target
                        || existing == &canonical
                        || (crate::network::is_remote_address(target) && existing.eq_ignore_ascii_case(target))
                }) else {
                    bail!("member {target:?} is not in this group");
                };
                next.remove(pos);
            }
        }
        if has_add {
            let additions = resolve_members(hub, group_id, &parse_string_array(args, "addMembers", false)?)?;
            for member in additions {
                push_unique_member(&mut next, member);
            }
        }
        if next.is_empty() {
            bail!("a group needs at least one bot");
        }
        let validated = crate::chat::group::valid_members(&hub.store, group_id, &next)?;
        patch.insert("members".into(), json!(validated));
    }

    if patch.len() == 1 {
        bail!("nothing to update: provide name, title, workspace, projects, members, addMembers, or removeMembers");
    }

    hub.update_bot(&Value::Object(patch))?;
    let updated =
        hub.store.bot(group_id)?.filter(|r| !r.deleted && r.config.is_group()).context("updated group not found")?;
    Ok(group_json(hub, &updated.config))
}

pub(super) fn message(hub: &Arc<Hub>, source: &BotConfig, turn: &str, args: &Value) -> Result<Value> {
    check_write(hub, turn, "message_group")?;
    let group_id = args
        .get("groupId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("groupId is required"))?;
    let row = hub
        .store
        .bot(group_id)?
        .filter(|r| !r.deleted && r.config.is_group())
        .ok_or_else(|| anyhow!("unknown or unavailable group"))?;

    let is_member = row.config.members.iter().any(|m| m == &source.id);
    if !is_member && !source.lead {
        bail!("bot is not a member of this group");
    }

    let message = args.get("message").and_then(Value::as_str).unwrap_or_default().trim();
    super::check_message(message)?;
    let request = group_admission::request(args, &source.id, &row.config.id, message)?;

    // Replay before mutable alias/member resolution: the original target set is immutable.
    if let Some(request) = &request
        && let Some((entry, receipt)) = group_admission::stored(hub, &request.id, &request.fingerprint)?
    {
        group_admission::capture(hub, "replayed");
        crate::chat::group::start_from(hub, &row.config, Lane::main(&row.config.id), entry.seq);
        return group_admission::response(&entry, &receipt);
    }

    let raw_mentions = args
        .get("mentions")
        .filter(|v| !v.is_null())
        .map(|_| parse_string_array(args, "mentions", false))
        .transpose()?;
    if let Some(raw_mentions) = &raw_mentions {
        for raw in raw_mentions {
            if let Err(error) = group_admission::validate_raw_target(raw) {
                group_admission::capture_request(hub, request.is_some(), "invalid_target");
                return Err(error);
            }
        }
    }
    let mentions = match raw_mentions {
        Some(raw_mentions) => match resolve_mentions(hub, source, &row.config, &raw_mentions) {
            Ok(mentions) => mentions,
            Err(error) => {
                group_admission::capture_request(hub, request.is_some(), "invalid_target");
                return Err(error);
            }
        },
        None => Vec::new(),
    };
    let lane = Lane::main(&row.config.id);
    let turn_num = hub.store.max_turn(&row.config.id) + 1;
    let mut data = json!({"text": message, "final": true, "author": source.id});
    if !mentions.is_empty() {
        data["mentions"] = json!(mentions);
    }
    crate::chat::group::normalize_route(hub, &row.config, EntryKind::Agent, &mut data);
    if data["route"]["missing"].as_array().is_some_and(|missing| !missing.is_empty()) {
        group_admission::capture_request(hub, request.is_some(), "invalid_target");
        bail!("mention target is not a group member; use a member ID, name, or all");
    }
    let routed_targets: Vec<String> = match data["route"]["targets"].as_array() {
        Some(targets) => targets.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>(),
        None => mentions.clone(),
    }
    .into_iter()
    .filter(|target| !target.eq_ignore_ascii_case(&source.id))
    .collect();
    let Some(admission_guard) = group_admission::admission_guard(hub, &source.id, &routed_targets)? else {
        group_admission::capture_request(hub, request.is_some(), "cycle");
        bail!("request would create an active bot-request cycle");
    };

    let mut receipt = json!({
        "groupId": row.config.id,
        "groupName": row.config.name,
        "author": source.id,
        "mentions": mentions,
        "status": "posted",
        "note": "Posted to the group chat. Replies stay in the group chat rather than returning to your 1-on-1 chat.",
    });
    if let Some(request) = &request {
        data["groupRequest"] = group_admission::marker(request, &receipt);
    }
    crate::chat::visuals::apply_to_entry_data(&mut data);
    crate::chat::file_refs::apply_for_bot(hub, &row.config.id, &mut data);
    let entry = if let Some(request) = &request {
        let (entry, added) = hub.add_entry_once(&request.id, &lane, EntryKind::Agent, turn_num, &data)?;
        if !added {
            let (entry, receipt) = group_admission::stored(hub, &request.id, &request.fingerprint)?
                .ok_or_else(|| anyhow!("stored group request is incomplete"))?;
            group_admission::capture(hub, "replayed");
            return group_admission::response(&entry, &receipt);
        }
        group_admission::capture(hub, "admitted");
        entry
    } else {
        hub.add_entry(&lane, EntryKind::Agent, turn_num, &data).ok_or_else(|| anyhow!("couldn't save group message"))?
    };
    drop(admission_guard);
    receipt["entryId"] = entry.id.clone().into();
    receipt["seq"] = entry.seq.into();
    hub.emit_bot(&row.config.id);
    crate::chat::group::start_from(hub, &row.config, lane, entry.seq);

    Ok(receipt)
}

fn resolve_mentions(hub: &Hub, source: &BotConfig, group: &BotConfig, raw_mentions: &[String]) -> Result<Vec<String>> {
    let members = crate::chat::group::members(hub, group);
    let mut resolved = Vec::new();
    let push_unique = |out: &mut Vec<String>, target: String| {
        let remote = crate::network::is_remote_address(&target);
        let duplicate = out
            .iter()
            .any(|existing| if remote { existing.eq_ignore_ascii_case(&target) } else { existing == &target });
        if !duplicate {
            out.push(target);
        }
    };

    for raw in raw_mentions {
        let token = raw.trim().trim_start_matches('@').trim();
        if token.is_empty() {
            bail!("mention target cannot be empty");
        }
        if token.eq_ignore_ascii_case("all") || token.eq_ignore_ascii_case("everyone") {
            push_unique(&mut resolved, "all".to_owned());
            continue;
        }

        let mut matched: Vec<&crate::chat::group::GroupMember> = members
            .iter()
            .filter(|m| {
                if crate::network::is_remote_address(&m.id) { m.id.eq_ignore_ascii_case(token) } else { m.id == token }
            })
            .collect();

        if matched.is_empty() {
            match hub.network.recipient(token) {
                Ok(Recipient::Here(local_id)) => {
                    matched = members.iter().filter(|m| m.id == local_id).collect();
                }
                Ok(Recipient::There(target)) => {
                    let addr = target.address.to_string();
                    matched = members
                        .iter()
                        .filter(|m| crate::network::is_remote_address(&m.id) && m.id.eq_ignore_ascii_case(&addr))
                        .collect();
                }
                Err(_) => {}
            }
        }

        if matched.is_empty()
            && let Some(local_id) = hub.network.bot_for(token)
        {
            matched = members.iter().filter(|m| m.id == local_id).collect();
        }

        if matched.is_empty() {
            let probe = format!("@{token}");
            matched = members.iter().filter(|m| crate::chat::group::names(&probe, m)).collect();
        }

        if matched.is_empty() {
            bail!("mention target is not a group member; use a member ID, name, or all");
        }

        let non_self: Vec<&crate::chat::group::GroupMember> =
            matched.iter().copied().filter(|m| m.id != source.id).collect();
        if non_self.is_empty() {
            bail!("mention target must be another group member");
        }
        for m in non_self {
            push_unique(&mut resolved, m.id.clone());
        }
    }

    Ok(resolved)
}

fn check_write(hub: &Hub, turn: &str, tool: &str) -> Result<()> {
    hub.ceilings.check_tool(turn, tool)?;
    if hub.team.answering(turn) {
        bail!("{tool} isn't available while answering another bot's request: say what you need in your reply");
    }
    if hub.runtime(turn).lane.is_some_and(|lane| lane.chat != turn) {
        if tool == "message_group" {
            bail!("{tool} isn't available in a group chat: reply directly in the room instead");
        }
        bail!("{tool} isn't available in a group chat: manage groups from your own chat instead");
    }
    Ok(())
}

fn optional_title(args: &Value) -> Result<Option<String>> {
    let title = args.get("title").filter(|v| !v.is_null());
    let description = args.get("description").filter(|v| !v.is_null());
    let Some(val) = title.or(description) else {
        return Ok(None);
    };
    let text = val.as_str().ok_or_else(|| anyhow!("title must be a string"))?;
    Ok(Some(checked_instructions(text)?.to_owned()))
}

fn optional_projects(args: &Value) -> Result<Option<Vec<String>>> {
    let workspace = args.get("workspace").filter(|v| !v.is_null());
    let projects = args.get("projects").filter(|v| !v.is_null());
    if workspace.is_some() && projects.is_some() {
        bail!("cannot combine workspace and projects");
    }
    if let Some(ws) = workspace {
        let path = ws.as_str().ok_or_else(|| anyhow!("workspace must be a string"))?.trim();
        return Ok(Some(if path.is_empty() { Vec::new() } else { vec![path.to_owned()] }));
    }
    if let Some(list) = projects {
        let arr = list.as_array().ok_or_else(|| anyhow!("projects must be an array of folder paths"))?;
        if arr.len() > 1 {
            bail!("a group chat can have at most one project workspace");
        }
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let path = item.as_str().ok_or_else(|| anyhow!("each entry in projects must be a string path"))?.trim();
            if path.is_empty() {
                bail!("workspace path cannot be empty");
            }
            out.push(path.to_owned());
        }
        return Ok(Some(out));
    }
    Ok(None)
}

fn parse_string_array(args: &Value, key: &str, allow_empty: bool) -> Result<Vec<String>> {
    let Some(items) = args.get(key).and_then(Value::as_array) else {
        bail!("{key} must be an array of bot IDs");
    };
    if !allow_empty && items.is_empty() {
        bail!("{key} must be a non-empty array of bot IDs");
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str() else {
            bail!("each entry in {key} must be a string bot ID or remote address");
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn resolve_members(hub: &Hub, group_id: &str, raw_ids: &[String]) -> Result<Vec<String>> {
    let mut resolved = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let canonical = resolve_member(hub, group_id, raw)?;
        push_unique_member(&mut resolved, canonical);
    }
    crate::chat::group::valid_members(&hub.store, group_id, &resolved)
}

fn push_unique_member(out: &mut Vec<String>, member: String) {
    let remote = crate::network::is_remote_address(&member);
    let duplicate =
        out.iter().any(|existing| if remote { existing.eq_ignore_ascii_case(&member) } else { existing == &member });
    if !duplicate {
        out.push(member);
    }
}

fn resolve_removal_target(hub: &Hub, target: &str) -> String {
    if let Ok(Recipient::Here(local_id)) = hub.network.recipient(target)
        && hub.store.bot(&local_id).ok().flatten().is_some()
    {
        return local_id;
    }
    if let Some(local_id) = hub.network.bot_for(target) {
        return local_id;
    }
    target.to_owned()
}

fn resolve_member(hub: &Hub, group_id: &str, raw: &str) -> Result<String> {
    let id = raw.trim();
    if id.is_empty() {
        bail!("member bot id cannot be empty");
    }
    if id == group_id {
        bail!("a group can't be a member of itself");
    }
    if let Some(row) = hub.store.bot(id)? {
        return local_member_id(&row, id);
    }
    if crate::network::is_remote_address(id) {
        if let Ok(Recipient::Here(local_id)) = hub.network.recipient(id)
            && let Some(row) = hub.store.bot(&local_id)?
        {
            return local_member_id(&row, id);
        }
        if let (_, Some((computer, network))) = crate::network::split_address(id) {
            let is_this_computer = hub.network.slots().iter().any(|slot| {
                network.is_none_or(|net| slot.id == net || slot.name.eq_ignore_ascii_case(net))
                    && slot.node.name().is_some_and(|mine| mine.eq_ignore_ascii_case(computer))
            });
            if is_this_computer {
                bail!("unknown local bot {id:?}: use an ID from list_bots");
            }
        }
        if let Err(err) = hub.network.recipient(id)
            && err.to_string().contains("use the full address")
        {
            return Err(err);
        }
        return Ok(id.to_owned());
    }
    if id.contains('@') {
        bail!(
            "invalid remote member address {id:?}: expected agent@computer or agent@computer.network (cloud assistants are not allowed)"
        );
    }
    if let Some(local_id) = hub.network.bot_for(id)
        && let Some(row) = hub.store.bot(&local_id)?
    {
        return local_member_id(&row, id);
    }
    bail!("unknown member bot {id:?}: use a local bot ID from list_bots or a remote address like agent@computer")
}

fn local_member_id(row: &BotRow, raw: &str) -> Result<String> {
    if row.deleted {
        bail!("bot {raw:?} has been deleted");
    }
    if row.config.is_group() {
        bail!("a group can't be a member of another group");
    }
    if row.config.is_thread() {
        bail!("a thread can't be a member of a group");
    }
    if row.config.hidden || row.config.plain || row.config.kind != BotKind::Agent {
        bail!("unknown or hidden bot: {raw}");
    }
    Ok(row.config.id.clone())
}

fn group_json(hub: &Hub, cfg: &BotConfig) -> Value {
    let member_details: Vec<Value> = cfg.members.iter().map(|id| member_detail(hub, id)).collect();
    let has_remote = member_details.iter().any(|m| m["remote"] == true);
    let mut out = json!({
        "id": cfg.id,
        "name": cfg.name,
        "description": cfg.description,
        "members": cfg.members,
        "projects": cfg.projects,
        "memberDetails": member_details,
        "hasRemoteMembers": has_remote,
    });
    if let Some(ws) = cfg.projects.first() {
        out["workspace"] = ws.clone().into();
    }
    if !cfg.description.is_empty() {
        out["title"] = cfg.description.clone().into();
    }
    out
}

fn member_detail(hub: &Hub, id: &str) -> Value {
    if crate::network::is_remote_address(id) {
        let (agent, at) = crate::network::split_address(id);
        let fallback_computer = at.map(|(c, n)| n.map_or_else(|| c.to_owned(), |net| format!("{c}.{net}")));
        if let Some(info) = hub.network.remote_member_info(id) {
            let computer =
                at.and_then(|(_, net)| net.map(|n| format!("{}.{n}", info.computer))).unwrap_or(info.computer);
            let mut out = json!({
                "id": id,
                "name": info.name,
                "remote": true,
                "computer": computer,
                "kind": info.kind,
            });
            if !info.about.is_empty() {
                out["description"] = info.about.into();
            }
            out
        } else {
            let mut out = json!({
                "id": id,
                "name": agent,
                "remote": true,
            });
            if let Some(computer) = fallback_computer {
                out["computer"] = computer.into();
            }
            out
        }
    } else if let Some(row) = hub.store.bot(id).ok().flatten().filter(|r| !r.deleted) {
        let mut out = json!({
            "id": row.config.id,
            "name": row.config.name,
            "remote": false,
            "kind": AgentKind::Codync,
        });
        if !row.config.description.is_empty() {
            out["description"] = row.config.description.into();
        }
        out
    } else {
        json!({
            "id": id,
            "name": id,
            "remote": false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Fixture;
    use super::super::{Turn, call};
    use crate::api::dispatch;
    use crate::store::Lane;
    use codync_network::Access;
    use serde_json::json;

    #[tokio::test]
    async fn create_list_and_update_group_with_local_and_remote_members() {
        let f = Fixture::new();

        // Initially empty.
        let initial = call(&f.hub, "a", "a", "list_groups", &json!({})).unwrap();
        assert_eq!(initial["total"], 0);
        assert_eq!(initial["groups"], json!([]));

        // Create a cross-computer group with local + remote (case-insensitively deduped) members.
        let created = call(
            &f.hub,
            "a",
            "a",
            "create_group",
            &json!({
                "name": "Cross Crew",
                "title": "Coordinate cross-machine reviews",
                "members": ["a", "reviewer@desk", "Reviewer@Desk", "ops@server.work"]
            }),
        )
        .unwrap();
        let group_id = created["id"].as_str().unwrap().to_owned();
        assert_eq!(created["name"], "Cross Crew");
        assert_eq!(created["title"], "Coordinate cross-machine reviews");
        assert_eq!(created["members"], json!(["a", "reviewer@desk", "ops@server.work"]));
        assert_eq!(created["hasRemoteMembers"], true);
        assert_eq!(created["alreadyExisted"], false);

        // Creating again with the exact same member set (reordered / different case) returns the existing group.
        let dup = call(
            &f.hub,
            "a",
            "a",
            "create_group",
            &json!({
                "name": "Another Name",
                "members": ["OPS@server.work", "a", "reviewer@desk"]
            }),
        )
        .unwrap();
        assert_eq!(dup["id"], group_id);
        assert_eq!(dup["name"], "Cross Crew");
        assert_eq!(dup["alreadyExisted"], true);

        // list_groups shows rich local & remote member details.
        let listed = call(&f.hub, "a", "a", "list_groups", &json!({})).unwrap();
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["groups"][0]["id"], group_id);
        let details = listed["groups"][0]["memberDetails"].as_array().unwrap();
        assert_eq!(details.len(), 3);
        assert_eq!(details[0]["id"], "a");
        assert_eq!(details[0]["remote"], false);
        assert_eq!(details[1]["id"], "reviewer@desk");
        assert_eq!(details[1]["remote"], true);
        assert_eq!(details[1]["computer"], "desk");
        assert_eq!(details[2]["id"], "ops@server.work");
        assert_eq!(details[2]["computer"], "server.work");

        // update_group: rename, update title, addMembers, removeMembers (case-insensitive remote match).
        let updated = call(
            &f.hub,
            "a",
            "a",
            "update_group",
            &json!({
                "groupId": &group_id,
                "name": "Cross Crew v2",
                "title": "Updated purpose",
                "addMembers": ["b"],
                "removeMembers": ["Reviewer@Desk"]
            }),
        )
        .unwrap();
        assert_eq!(updated["name"], "Cross Crew v2");
        assert_eq!(updated["title"], "Updated purpose");
        assert_eq!(updated["members"], json!(["a", "ops@server.work", "b"]));

        // Full replacement of members.
        let replaced = call(
            &f.hub,
            "a",
            "a",
            "update_group",
            &json!({
                "groupId": &group_id,
                "members": ["b", "qa@desk"]
            }),
        )
        .unwrap();
        assert_eq!(replaced["members"], json!(["b", "qa@desk"]));

        f.shutdown().await;
    }

    #[tokio::test]
    async fn group_tools_reject_invalid_arguments_and_member_addresses() {
        let f = Fixture::new();

        // Hide bot `c` and create an existing group `g1`.
        let mut hidden_c = f.hub.store.bot("c").unwrap().unwrap().config;
        hidden_c.hidden = true;
        f.hub.store.save_bot(&hidden_c).unwrap();
        let existing_group =
            call(&f.hub, "a", "a", "create_group", &json!({"name": "Existing", "members": ["a", "reviewer@desk"]}))
                .unwrap();
        let group_id = existing_group["id"].as_str().unwrap().to_owned();

        // create_group validation errors.
        for bad_args in [
            json!({"name": "   ", "members": ["a"]}),
            json!({"name": "x".repeat(81), "members": ["a"]}),
            json!({"name": "Empty", "members": []}),
            json!({"name": "Missing", "members": ["missing-local"]}),
            json!({"name": "Hidden", "members": ["c"]}),
            json!({"name": "Nested", "members": [&group_id]}),
            json!({"name": "Cloud", "members": ["assistant@cloud"]}),
            json!({"name": "BadSpace", "members": ["bad host@desk"]}),
            json!({"name": "TwoAt", "members": ["a@b@desk"]}),
            json!({"name": "MissingComp", "members": ["agent@"]}),
            json!({"name": "MissingAgent", "members": ["@desk"]}),
            json!({"name": "NonString", "members": [123]}),
        ] {
            assert!(call(&f.hub, "a", "a", "create_group", &bad_args).is_err(), "should fail: {bad_args}");
        }

        // update_group validation errors.
        for bad_args in [
            json!({"groupId": "no-such-group", "name": "Nope"}),
            json!({"groupId": "b", "name": "Not a group"}),
            json!({"groupId": &group_id}),
            json!({"groupId": &group_id, "name": "  "}),
            json!({"groupId": &group_id, "members": []}),
            json!({"groupId": &group_id, "members": ["a"], "addMembers": ["b"]}),
            json!({"groupId": &group_id, "removeMembers": ["not-in-group"]}),
            json!({"groupId": &group_id, "removeMembers": ["a", "reviewer@desk"]}),
            json!({"groupId": &group_id, "addMembers": ["assistant@cloud"]}),
            json!({"groupId": &group_id, "addMembers": [&group_id]}),
            json!({"groupId": &group_id, "addMembers": ["c"]}),
        ] {
            assert!(call(&f.hub, "a", "a", "update_group", &bad_args).is_err(), "should fail: {bad_args}");
        }

        // Verify group remained untouched.
        let listed = call(&f.hub, "a", "a", "list_groups", &json!({})).unwrap();
        assert_eq!(listed["groups"][0]["name"], "Existing");
        assert_eq!(listed["groups"][0]["members"], json!(["a", "reviewer@desk"]));

        f.shutdown().await;
    }

    #[tokio::test]
    async fn ceilings_request_turns_and_group_turns_forbid_group_writes_but_allow_list_groups() {
        let f = Fixture::new();
        let created = call(&f.hub, "a", "a", "create_group", &json!({"name": "Room", "members": ["a", "b"]})).unwrap();
        let group_id = created["id"].as_str().unwrap().to_owned();

        // 1. Under a network ceiling: list_groups works (even through teamCall API), writes are refused.
        f.hub.ceilings.set("a", Access::Auto);
        let listed = dispatch(
            &f.hub,
            &crate::api::devices::Caller::Local,
            "teamCall",
            json!({"botId": "a", "name": "list_groups", "arguments": {}}),
        )
        .await
        .unwrap();
        assert_eq!(listed["total"], 1);
        for (tool, args) in [
            ("create_group", json!({"name": "Blocked", "members": ["a"]})),
            ("update_group", json!({"groupId": &group_id, "name": "Blocked"})),
            ("message_group", json!({"groupId": &group_id, "message": "Blocked"})),
        ] {
            let err = dispatch(
                &f.hub,
                &crate::api::devices::Caller::Local,
                "teamCall",
                json!({"botId": "a", "name": tool, "arguments": args}),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("a computer the user trusts less"), "{tool}: {err}");
            assert!(call(&f.hub, "a", "a", tool, &args).is_err(), "direct call also refuses {tool}");
        }
        f.hub.ceilings.set("a", Access::Ask);
        assert!(
            call(&f.hub, "a", "a", "message_group", &json!({"groupId": &group_id, "message": "AskBlocked"})).is_err(),
            "Access::Ask ceiling also refuses message_group"
        );
        f.hub.ceilings.set("a", Access::Allow);

        // 2. Answering another bot's request (Turn::Request): list_groups allowed, writes refused.
        f.hub.team.start_turn("a", Turn::Request);
        assert!(call(&f.hub, "a", "a", "list_groups", &json!({})).is_ok());
        for (tool, args) in [
            ("create_group", json!({"name": "FromReq", "members": ["a"]})),
            ("update_group", json!({"groupId": &group_id, "name": "FromReq"})),
            ("message_group", json!({"groupId": &group_id, "message": "FromReq"})),
        ] {
            let err = call(&f.hub, "a", "a", tool, &args).unwrap_err();
            assert!(err.to_string().contains("answering another bot's request"), "{tool}: {err}");
        }
        f.hub.team.start_turn("a", Turn::Chat(0));

        // 3. Inside a group chat turn (lane.chat != turn): writes refused.
        f.hub.set_runtime("a", |r| r.lane = Some(Lane::main(&group_id)));
        for (tool, args) in [
            ("create_group", json!({"name": "FromRoom", "members": ["a"]})),
            ("update_group", json!({"groupId": &group_id, "name": "FromRoom"})),
            ("message_group", json!({"groupId": &group_id, "message": "FromRoom"})),
        ] {
            let err = call(&f.hub, "a", "a", tool, &args).unwrap_err();
            assert!(err.to_string().contains("group chat"), "{tool}: {err}");
        }

        f.shutdown().await;
    }

    #[tokio::test]
    async fn message_group_validates_membership_targets_and_persists_sender_identity() {
        let f = Fixture::new();
        let created =
            call(&f.hub, "a", "a", "create_group", &json!({"name": "Target Room", "members": ["a", "reviewer@desk"]}))
                .unwrap();
        let group_id = created["id"].as_str().unwrap().to_owned();

        // Member `a` posts with a remote mention (`@Reviewer@desk`).
        let posted = call(
            &f.hub,
            "a",
            "a",
            "message_group",
            &json!({
                "groupId": &group_id,
                "message": "please review this diff",
                "mentions": ["@Reviewer@desk"]
            }),
        )
        .unwrap();
        assert_eq!(posted["groupId"], group_id);
        assert_eq!(posted["author"], "a");
        assert_eq!(posted["mentions"], json!(["reviewer@desk"]));
        assert_eq!(posted["status"], "posted");

        let entry = f.hub.store.entry(posted["entryId"].as_str().unwrap()).unwrap();
        assert_eq!(entry.kind, "agent");
        assert_eq!(entry.data["author"], "a");
        assert_eq!(entry.data["final"], true);
        assert_eq!(entry.data["text"], "please review this diff");
        assert_eq!(entry.data["mentions"], json!(["reviewer@desk"]));

        // `mentions: ["all"]` normalizes to `["all"]`.
        let all_post = call(
            &f.hub,
            "a",
            "a",
            "message_group",
            &json!({"groupId": &group_id, "message": "heads up", "mentions": ["@everyone"]}),
        )
        .unwrap();
        assert_eq!(all_post["mentions"], json!(["all"]));

        // Non-member non-lead bot `b` (even with manageTeam: true) is rejected.
        let err = call(&f.hub, "b", "b", "message_group", &json!({"groupId": &group_id, "message": "intrude"}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("not a member"), "{err}");

        // Lead bot `b` may post to the group even when not in `members`.
        let mut lead_b = f.hub.store.bot("b").unwrap().unwrap().config;
        lead_b.lead = true;
        f.hub.store.save_bot(&lead_b).unwrap();
        let lead_post = call(
            &f.hub,
            "b",
            "b",
            "message_group",
            &json!({"groupId": &group_id, "message": "lead announcement", "mentions": ["a"]}),
        )
        .unwrap();
        assert_eq!(lead_post["author"], "b");
        assert_eq!(lead_post["mentions"], json!(["a"]));

        // Invalid arguments, unknown/non-group groupId, invalid/non-member/self mentions are rejected.
        for bad_args in [
            json!({"groupId": "", "message": "hi"}),
            json!({"groupId": "no-such-group", "message": "hi"}),
            json!({"groupId": "b", "message": "hi"}),
            json!({"groupId": &group_id, "message": "   "}),
            json!({"groupId": &group_id, "message": "hi", "mentions": []}),
            json!({"groupId": &group_id, "message": "hi", "mentions": [123]}),
            json!({"groupId": &group_id, "message": "hi", "mentions": [""]}),
            json!({"groupId": &group_id, "message": "hi", "mentions": ["c"]}),
            json!({"groupId": &group_id, "message": "hi", "mentions": ["missing@desk"]}),
            json!({"groupId": &group_id, "message": "hi", "mentions": ["a"]}),
        ] {
            assert!(call(&f.hub, "a", "a", "message_group", &bad_args).is_err(), "should fail: {bad_args}");
        }

        // Stop any triggered room turn before teardown.
        crate::chat::group::stop(&f.hub, &group_id);
        f.shutdown().await;
    }

    #[tokio::test]
    async fn create_and_update_group_with_workspace() {
        let f = Fixture::new();
        let dir = std::env::temp_dir().join(format!("codync-team-ws-{}", uuid::Uuid::new_v4()));
        let ws1 = dir.join("ws1");
        let ws2 = dir.join("ws2");
        std::fs::create_dir_all(&ws1).unwrap();
        std::fs::create_dir_all(&ws2).unwrap();

        let unbound =
            call(&f.hub, "a", "a", "create_group", &json!({"name": "Unbound", "members": ["a", "b"]})).unwrap();
        assert_eq!(unbound["projects"], json!([]));
        assert!(unbound.get("workspace").is_none());

        let bound =
            call(&f.hub, "a", "a", "create_group", &json!({"name": "Bound", "members": ["a", "b"], "workspace": ws1}))
                .unwrap();
        let bound_id = bound["id"].as_str().unwrap().to_owned();
        assert_ne!(bound_id, unbound["id"]);
        assert_eq!(bound["projects"], json!([ws1]));
        assert_eq!(bound["workspace"], json!(ws1));
        assert_eq!(bound["alreadyExisted"], false);

        let dup =
            call(&f.hub, "a", "a", "create_group", &json!({"name": "Dup", "members": ["b", "a"], "projects": [&ws1]}))
                .unwrap();
        assert_eq!(dup["id"], bound_id);
        assert_eq!(dup["alreadyExisted"], true);

        let updated =
            call(&f.hub, "a", "a", "update_group", &json!({"groupId": &bound_id, "projects": [&ws2]})).unwrap();
        assert_eq!(updated["projects"], json!([ws2]));
        assert_eq!(updated["workspace"], json!(ws2));

        let cleared = call(&f.hub, "a", "a", "update_group", &json!({"groupId": &bound_id, "workspace": ""})).unwrap();
        assert_eq!(cleared["projects"], json!([]));
        assert!(cleared.get("workspace").is_none());

        assert!(
            call(
                &f.hub,
                "a",
                "a",
                "create_group",
                &json!({"name": "Bad", "members": ["a"], "workspace": dir.join("missing")})
            )
            .is_err()
        );
        assert!(
            call(
                &f.hub,
                "a",
                "a",
                "update_group",
                &json!({"groupId": &bound_id, "workspace": &ws1, "projects": [&ws2]})
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
        f.shutdown().await;
    }
}
