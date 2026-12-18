//! Local group tools for the `manage` MCP server: list, create and update this computer's groups.
//! The bot-facing tools and dispatch stay in `manage.rs`; this module holds the group rules.

use super::{
    APPROVAL_TIMEOUT, Arc, BTreeSet, BotConfig, Context, Hub, Instant, Manager, Map, OwnAction, Refused, Result, Value,
    anyhow, approve, bail, checked_instructions, checked_name, json, notice, text,
};

fn is_local_group(row: &crate::store::BotRow) -> bool {
    !row.deleted && row.config.is_group() && row.config.conversation.is_none()
}

/// A group's setup: what a manager can learn about it, never its chat.
pub(crate) fn group_list(hub: &Hub) -> Result<Vec<Value>> {
    hub.store
        .bots()?
        .into_iter()
        .filter(is_local_group)
        .map(|row| {
            let members: Vec<Value> = row
                .config
                .members
                .iter()
                .map(|id| {
                    // A missing member keeps a placeholder; a storage failure is real and must not be hidden.
                    let name = match hub.store.bot(id)? {
                        Some(row) => row.config.name,
                        None if crate::network::is_remote_address(id) => {
                            hub.network.remote_member_info(id).map(|i| i.name).unwrap_or_else(|| id.clone())
                        }
                        None => "(unknown)".to_owned(),
                    };
                    Ok(json!({"id": id, "name": name}))
                })
                .collect::<Result<_>>()?;
            let mut out = json!({
                "id": row.config.id, "name": row.config.name, "topic": row.config.description,
                "members": members, "projects": row.config.projects, "createdBy": row.config.created_by,
            });
            if let Some(ws) = row.config.projects.first() {
                out["workspace"] = ws.clone().into();
            }
            Ok(out)
        })
        .collect::<Result<_>>()
}

pub(crate) async fn create_group(hub: &Arc<Hub>, manager: &Manager, args: &Value) -> Result<Value> {
    let deadline = Instant::now() + APPROVAL_TIMEOUT;
    let name = text(args, "name")?.context("name is required")?;
    let name = checked_name(&name)?;
    let topic = group_topic(args)?;
    let members = group_members(hub, "", &member_ids(args, "members")?)?;
    let projects = group_projects(args)?;
    // Leave `description` out when there is no topic: a group's description is a plain string, and
    // null would fail deserialization (`create_group` with just name + members must work).
    let mut body = json!({"kind": "group", "name": name, "members": members, "createdBy": manager.bot.id.clone()});
    if let Some(topic) = topic {
        body["description"] = json!(topic);
    }
    if let Some(projects) = projects.as_ref().filter(|p| !p.is_empty()) {
        body["projects"] = json!(projects);
    }
    let cfg = crate::agent::new_bot::with_defaults(hub, body).await?;
    crate::hub::validate(&cfg)?;
    // Same members and workspace reopen an existing group (`Hub::create_bot`) and ignore the requested
    // name and topic. The card has to describe the group that write will return, not a new one.
    let reuse = crate::chat::group::with_members(&hub.store, &cfg.members, &cfg.projects)?;
    let (title, lines, reopen) = if let Some(existing) = &reuse {
        let have = group_bot(hub, existing)?;
        let lines = group_card(&have.name, &have.description, &have.members, &have.projects, hub)?;
        (format!("Open group {}", have.name), lines, Some(have))
    } else {
        let lines = group_card(name, &cfg.description, &cfg.members, &cfg.projects, hub)?;
        (format!("Create group {name}"), lines, None)
    };
    approve(hub, &manager.caller, OwnAction::Team, title, lines, deadline).await?;
    let expected = reopen.clone();
    let created = {
        let hub = hub.clone();
        let checking = hub.clone();
        tokio::task::spawn_blocking(move || {
            hub.create_bot_if(cfg, move |cfg, requested| {
                // Every member shown on the card must still be live and eligible; never let `valid_members`
                // silently drop a bot deleted while the card waited. `requested` is the original roster:
                // the config's one is only normalized after this check.
                ensure_members_available(&checking, requested, "look at the groups again and retry")?;
                if let Some(expected) = &expected {
                    // Reopen mode must stay bound to the exact existing group shown on the card; if it was
                    // deleted or its setup/members changed meanwhile, refuse rather than creating a new group.
                    let current = checking.store.bot(&expected.id)?.filter(is_local_group).ok_or_else(|| {
                        Refused::error(
                            "stale",
                            "the group was removed while your card was up; look at the groups again and retry"
                                .to_owned(),
                        )
                    })?;
                    if current.config.name != expected.name
                        || current.config.description != expected.description
                        || current.config.members != expected.members
                        || current.config.projects != expected.projects
                    {
                        return Err(Refused::error(
                            "stale",
                            "the group changed while your card was up; look at the groups again and retry".to_owned(),
                        ));
                    }
                    if crate::chat::group::with_members(&checking.store, requested, &cfg.projects)?
                        != Some(expected.id.clone())
                    {
                        return Err(Refused::error(
                            "stale",
                            "the group changed while your card was up; look at the groups again and retry".to_owned(),
                        ));
                    }
                } else if crate::chat::group::with_members(&checking.store, requested, &cfg.projects)?.is_some() {
                    // Create mode must not silently reopen a group that appeared while the card waited.
                    return Err(Refused::error(
                        "stale",
                        "a group with these members already exists; look at the groups again and retry".to_owned(),
                    ));
                }
                Ok(())
            })
        })
        .await??
    };
    let id = created["id"].as_str().context("the new group has no id")?;
    // Same members and workspace reopen an existing group: the name and the notice are the group's, not the request's.
    let opened = reopen.as_ref().is_some_and(|have| have.id == id);
    if reopen.is_some() && !opened {
        return Err(Refused::error(
            "stale",
            "the group changed while your card was up; look at the groups again and retry".to_owned(),
        ));
    }
    let fallback_name = reopen.as_ref().map_or(name, |have| have.name.as_str());
    let created_name = created["name"].as_str().unwrap_or(fallback_name);
    let verb = if opened { "Opened" } else { "Created" };
    notice(hub, &manager.caller.id, &format!("{verb} group {created_name}"));
    Ok(json!({"group": group_detail(hub, id)?}))
}

pub(crate) async fn update_group(hub: &Arc<Hub>, manager: &Manager, args: &Value) -> Result<Value> {
    let deadline = Instant::now() + APPROVAL_TIMEOUT;
    let id = text(args, "groupId")?.context("groupId is required")?;
    let target = group_bot(hub, &id)?;
    let mut patch = Map::new();
    let mut changed = Vec::new();
    if let Some(name) = text(args, "name")? {
        patch.insert("name".into(), checked_name(&name)?.into());
        changed.push("name");
    }
    if let Some(topic) = group_topic(args)? {
        patch.insert("description".into(), topic.into());
        changed.push("topic");
    }
    if let Some(projects) = group_projects(args)?
        && projects != target.projects
    {
        patch.insert("projects".into(), json!(projects));
        changed.push("workspace");
    }
    let set_members = !args["members"].is_null();
    let adding = !args["addMembers"].is_null();
    let removing = !args["removeMembers"].is_null();
    if set_members && (adding || removing) {
        bail!("use members to replace the list, or addMembers and removeMembers to adjust it, not both");
    }
    let mut members = target.members.clone();
    if set_members {
        members = member_ids(args, "members")?;
    }
    let add = if adding {
        let list = member_ids(args, "addMembers")?;
        if members_unique(&list).len() != list.len() {
            bail!("addMembers cannot list the same bot twice");
        }
        Some(list)
    } else {
        None
    };
    let remove = if removing {
        let list = member_ids(args, "removeMembers")?;
        if members_unique(&list).len() != list.len() {
            bail!("removeMembers cannot list the same bot twice");
        }
        Some(list)
    } else {
        None
    };
    if let (Some(add), Some(remove)) = (&add, &remove)
        && let Some(both) = add.iter().find(|m| remove.contains(m))
    {
        bail!("{both} cannot be in both addMembers and removeMembers");
    }
    if let Some(add) = add {
        for m in &add {
            if members.iter().any(|old| old == m) {
                bail!("{m} is already in the group");
            }
        }
        members.extend(add);
    }
    if let Some(remove) = remove {
        for m in &remove {
            if !members.iter().any(|old| old == m) {
                bail!("{m} isn't in the group");
            }
        }
        members.retain(|old| !remove.contains(old));
    }
    if set_members || adding || removing {
        members = group_members(hub, &id, &members)?;
        // Order matters: the room asks members in list order, so reordering is a real change.
        // Identical list and order is a no-op so a name or topic change can still go through.
        if members != target.members {
            patch.insert("members".into(), json!(members));
            changed.push("members");
        }
    }
    if changed.is_empty() {
        bail!("nothing to change");
    }
    let mut lines = Vec::new();
    if let Some(name) = patch.get("name").and_then(Value::as_str) {
        lines.push(format!("Name: {name}"));
    }
    if let Some(topic) = patch.get("description").and_then(Value::as_str) {
        lines.push(format!("Topic: {}", if topic.is_empty() { "(none)" } else { topic }));
    }
    if let Some(projects) = patch.get("projects").and_then(Value::as_array) {
        let ws = projects.first().and_then(Value::as_str).unwrap_or("(none)");
        lines.push(format!("Workspace: {ws}"));
    }
    if let Some(members) = patch.get("members").and_then(Value::as_array) {
        let ids: Vec<String> = members.iter().filter_map(Value::as_str).map(str::to_owned).collect();
        lines.push(format!("Members: {}", member_names(hub, &ids)?));
    }
    approve(hub, &manager.caller, OwnAction::Team, format!("Change group {}", target.name), lines.join("\n"), deadline)
        .await?;
    // The user may have edited the group while the card waited. Recheck the saved name, topic,
    // members and workspace inside the same `emit_lock` as the write. The card itself bumps `rev`
    // (in this room the member goes NeedsYou and `emit_bot` touches the group) without changing what
    // is saved, so a rev compare would refuse a change the user just allowed.
    patch.insert("id".into(), id.clone().into());
    let patch = Value::Object(patch);
    let writing = hub.clone();
    let checking = hub.clone();
    let saved_name = target.name.clone();
    let saved_topic = target.description.clone();
    let saved_members = target.members.clone();
    let saved_projects = target.projects.clone();
    let wanted_members = patch
        .get("members")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<String>>());
    tokio::task::spawn_blocking(move || {
        writing.update_bot_or_missing_if(&patch, move |row| {
            let Some(row) = row else {
                return Err(Refused::error(
                    "stale",
                    "the group was removed while your card was up; look at the groups again and retry".to_owned(),
                ));
            };
            let same = is_local_group(row)
                && row.config.name == saved_name
                && row.config.description == saved_topic
                && row.config.members == saved_members
                && row.config.projects == saved_projects;
            if !same {
                return Err(Refused::error(
                    "stale",
                    "the group changed while your card was up; look at its members again and retry".to_owned(),
                ));
            }
            // A member added or kept on the card may have been deleted while it waited: refuse rather than
            // let `valid_members` silently drop it and write a group short of what was shown.
            if let Some(ids) = &wanted_members {
                ensure_members_available(&checking, ids, "look at its members again and retry")?;
            }
            Ok(())
        })
    })
    .await??;
    notice(hub, &manager.caller.id, &format!("Updated {}: {}", target.name, changed.join(", ")));
    Ok(json!({"group": group_detail(hub, &id)?}))
}

/// `topic` is the group's About text; `description` is the older wire name the clients use too.
fn group_topic(args: &Value) -> Result<Option<String>> {
    let topic = text(args, "topic")?;
    let description = text(args, "description")?;
    match (topic, description) {
        (Some(a), Some(b)) if a != b => bail!("topic and description must agree"),
        (Some(a), _) | (_, Some(a)) => Ok(Some(checked_instructions(&a)?.to_owned())),
        _ => Ok(None),
    }
}

/// Optional shared workspace (`workspace` string or single-item `projects` array), checked before any card.
fn group_projects(args: &Value) -> Result<Option<Vec<String>>> {
    let workspace = &args["workspace"];
    let projects = &args["projects"];
    if !workspace.is_null() && !projects.is_null() {
        bail!("cannot combine workspace and projects");
    }
    let out = if !workspace.is_null() {
        let path = workspace.as_str().context("workspace must be text")?.trim();
        if path.is_empty() { Vec::new() } else { vec![path.to_owned()] }
    } else if !projects.is_null() {
        let arr = projects.as_array().context("projects must be a list of folder paths")?;
        if arr.len() > 1 {
            bail!("a group chat can have at most one project workspace");
        }
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let path = item.as_str().context("each entry in projects must be text")?.trim();
            if path.is_empty() {
                bail!("workspace path cannot be empty");
            }
            out.push(path.to_owned());
        }
        out
    } else {
        return Ok(None);
    };
    for path in &out {
        let dir = std::path::Path::new(path);
        if dir.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            bail!("workspace path cannot contain '..'");
        }
        crate::agent::workspace::check_project_folder(path)?;
        crate::network::workspace_proxy::validate_group_workspace_dir(dir)?;
    }
    Ok(Some(out))
}

/// A group id must name an undeleted group on this computer (never a two-bot conversation).
fn group_bot(hub: &Hub, id: &str) -> Result<BotConfig> {
    hub.store.bot(id)?.filter(is_local_group).map(|row| row.config).ok_or_else(|| anyhow!("unknown group"))
}

/// What an approval card shows for a group: its name, topic/workspace (when set) and members.
fn group_card(name: &str, topic: &str, members: &[String], projects: &[String], hub: &Hub) -> Result<String> {
    let mut lines = vec![format!("Name: {name}")];
    if !topic.is_empty() {
        lines.push(format!("Topic: {topic}"));
    }
    if let Some(ws) = projects.first() {
        lines.push(format!("Workspace: {ws}"));
    }
    lines.push(format!("Members: {}", member_names(hub, members)?));
    Ok(lines.join("\n"))
}

/// The `members` strings: a non-empty list of bot ids.
fn member_ids(args: &Value, key: &str) -> Result<Vec<String>> {
    let list = args[key].as_array().with_context(|| format!("{key} must be a list of bot ids"))?;
    if list.is_empty() {
        bail!("{key} must name at least one bot");
    }
    list.iter()
        .map(|v| {
            let id = v.as_str().with_context(|| format!("{key} must be a list of bot ids"))?.trim();
            if id.is_empty() || crate::store::is_side_id(id) {
                bail!("{key} must name a bot of this computer, not a thread or an empty id");
            }
            Ok(id.to_owned())
        })
        .collect()
}

/// Member ids without repeats, keeping their order.
fn members_unique(ids: &[String]) -> BTreeSet<&str> {
    ids.iter().map(String::as_str).collect()
}

fn is_eligible_member(row: &crate::store::BotRow) -> bool {
    !row.deleted && row.config.kind == crate::store::BotKind::Agent && !row.config.plain && !row.config.is_thread()
}

/// Verifies under the save lock that every member shown on the card is still live and eligible, propagating storage
/// errors directly and reporting vanished members as `Refused("stale")`.
pub(super) fn ensure_members_available(hub: &Hub, ids: &[String], retry_hint: &str) -> Result<()> {
    for id in ids {
        let live = hub.store.bot(id)?.is_some_and(|row| is_eligible_member(&row));
        if !live {
            return Err(Refused::error(
                "stale",
                format!("a member of the group ({id}) is no longer available; {retry_hint}"),
            ));
        }
    }
    Ok(())
}

/// Members that exist here, are agent bots, and aren't plain boxes, threads or deleted: the group model's own check too.
fn group_members(hub: &Hub, group_id: &str, ids: &[String]) -> Result<Vec<String>> {
    for id in ids {
        match hub.store.bot(id)? {
            Some(row) if is_eligible_member(&row) => {}
            Some(row) if row.config.is_group() => bail!("a group can't be a member of another group"),
            Some(row) if row.config.is_thread() => {
                bail!("members must name a bot of this computer, not a thread")
            }
            _ => bail!("unknown or unavailable bot {id}"),
        }
    }
    if members_unique(ids).len() != ids.len() {
        bail!("a group can't have the same bot twice");
    }
    crate::chat::group::valid_members(&hub.store, group_id, ids)
}

pub(super) fn member_names(hub: &Hub, ids: &[String]) -> Result<String> {
    let names: Vec<String> = ids
        .iter()
        .map(|id| {
            Ok(match hub.store.bot(id)? {
                Some(row) => row.config.name,
                None if crate::network::is_remote_address(id) => {
                    hub.network.remote_member_info(id).map(|i| i.name).unwrap_or_else(|| id.clone())
                }
                None => id.clone(),
            })
        })
        .collect::<Result<_>>()?;
    Ok(names.join(", "))
}

/// The group in a tool's result: the same fields `list_groups` shows.
fn group_detail(hub: &Hub, id: &str) -> Result<Value> {
    group_list(hub)?.into_iter().find(|g| g["id"] == id).ok_or_else(|| anyhow!("unknown group"))
}
