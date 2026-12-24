//! Creating, changing and deleting bots.

use super::{Hub, patch, projects, sections, validate};
use crate::LockExt;
use crate::agent::bot::Cmd;
use crate::store::BotConfig;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::sync::Arc;

/// Who changes a bot: a client saving its bot form, or the host itself (a chat's agent pick, a bot's own tools).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Form,
    Host,
}

impl Hub {
    /// Makes `cfg` ready to save over `before` (none: a new bot). Called under `emit_lock`, with the save: its login
    /// profile can't be removed in between (`login_profiles::remove`).
    fn settle_config(&self, cfg: &mut BotConfig, before: Option<&BotConfig>) -> Result<()> {
        crate::agent::login_profiles::settle(&self.store, cfg)?;
        crate::agent::fallback::tidy(cfg);
        // Host owns mode compatibility: an agent without permission modes (Pi) can't run another agent's mode —
        // a thinking level an older host read as a mode, or a mode carried over from a previous agent. Settle both
        // the chat's and the threads' modes here so every client and every save path gets the same result.
        let threads_backend =
            cfg.thread_agent.as_ref().map_or_else(|| cfg.backend.clone(), |step| step.backend.clone());
        cfg.mode = codync_agent::modes::settle(&cfg.backend, cfg.mode.take());
        cfg.thread_mode = codync_agent::modes::settle(&threads_backend, cfg.thread_mode.take());
        // A model picked for an agent the computer no longer has: nothing in the apps could clear it.
        cfg.dream_models.retain(|agent, _| codync_agent::backends::is_known(agent));
        cfg.section = sections::normalize_section(cfg.section.as_deref())?;
        projects::settle(cfg, before)?;
        if cfg.is_group() {
            cfg.remote_group_workspace = None;
            if cfg.projects.is_empty() {
                cfg.remote_workspace_access = None;
            }
        }
        // ponytail: validated under the lock, so a workspace folder on a hung network share (its `is_dir`)
        // stalls every bot's events until it answers. Upgrade: build and validate outside the lock from a
        // snapshot, then save under it only if the stored config is unchanged (compare the serialized configs,
        // not rev), else retry.
        validate(cfg)?;
        crate::agent::workspace::prepare(cfg)
    }

    pub fn create_bot(self: &Arc<Self>, cfg: BotConfig) -> Result<Value> {
        self.create_bot_if(cfg, |_, _| Ok(()))
    }

    /// Creates `cfg` like [`Self::create_bot`], but runs `check` inside the same `emit_lock` as the save,
    /// handing it the config and the **original** member list: a caller that waited on an approval card can
    /// refuse a member deleted meanwhile without a read-then-write gap (`chat::manage::groups`). Group member
    /// normalization and the "open the existing group" lookup happen after that check, under the same lock,
    /// so neither can turn a vanished member into a shorter group.
    pub fn create_bot_if(
        self: &Arc<Self>,
        mut cfg: BotConfig,
        check: impl FnOnce(&BotConfig, &[String]) -> Result<()>,
    ) -> Result<Value> {
        cfg.id = uuid::Uuid::new_v4().to_string();
        cfg.created_at = crate::store::now_ms();
        cfg.position = self.new_bot_position()?;
        // Only the host makes two bots' conversation.
        cfg.conversation = None;
        // No name yet (Grok Bot's flow): it gets one after its first few conversations.
        cfg.auto_name = !cfg.is_group() && cfg.name.trim().is_empty();
        if cfg.auto_name {
            crate::chat::naming::PLACEHOLDER.clone_into(&mut cfg.name);
        }
        let closed = !cfg.reachable_by_assistants && !cfg.plain && !cfg.is_thread() && !cfg.is_group();
        let requested_members = cfg.members.clone();
        let existing = {
            let _g = self.emit_lock.locked();
            self.settle_config(&mut cfg, None)?;
            // Codync's memory goes off only beside the harness's own, as an edit settles it (`own_memory::settle`).
            cfg.codync_memory |= !crate::agent::own_memory::kept(&cfg);
            check(&cfg, &requested_members)?;
            if cfg.is_group() {
                cfg.members = crate::chat::group::valid_members(&self.store, &cfg.id, &cfg.members)?;
            }
            // The same bots and project workspace again: open the group they already share (Grok Bot's rule).
            if cfg.is_group()
                && let Some(existing) = crate::chat::group::with_members(&self.store, &cfg.members, &cfg.projects)?
            {
                Some(existing)
            } else {
                // Closed to cloud assistants right before its row is saved: a refused rule (a full table) refuses the
                // bot, instead of leaving it saved live without its actor (#715).
                if closed {
                    crate::access::set_open_to_cloud(&self.store, &cfg.id, false)?;
                }
                if let Err(refused) = self.store.save_bot(&cfg) {
                    if closed && let Err(e) = crate::access::forget(&self.store, crate::access::Kind::Cloud, &cfg.id) {
                        tracing::warn!(bot = %cfg.id, error = format!("{e:#}"), "couldn't drop a refused bot's access row");
                    }
                    return Err(refused);
                }
                None
            }
        };
        if let Some(existing) = existing {
            return Ok(self.bot_value(&existing).unwrap_or(Value::Null));
        }
        projects::changed(self, &[], &cfg.projects);
        crate::agent::project_settings::offer(self, None, &cfg);
        if closed {
            crate::access::api::applied(self);
        } else {
            crate::network::publish(self);
        }
        if cfg.is_group() {
            crate::chat::group::sync_remote_workspaces(self, &cfg, &[], false);
        } else {
            self.start_actor(&cfg.id)?;
            crate::market::agent_sign_in::ask_before_first_message(self, &cfg);
        }
        self.emit_bot(&cfg.id);
        crate::usage::bots_changed(self);
        Ok(self.bot_value(&cfg.id).unwrap_or(Value::Null))
    }

    pub fn update_bot(self: &Arc<Self>, patch: &Value) -> Result<Value> {
        self.update_bot_if(patch, |_| Ok(()))
    }

    /// Applies `patch` from a client's bot form (`updateBot`): the one save that can carry an old copy of the bot, so
    /// the one whose putting an agent straight back is reported (`agent_flip`).
    pub fn save_bot_form(self: &Arc<Self>, patch: &Value) -> Result<Value> {
        self.apply_bot_patch(patch, |_| Ok(()), Source::Form)
    }

    /// Applies `patch` like [`Self::update_bot`], but runs `check` on the live row inside the same `emit_lock` as
    /// the write: a caller that waited on an approval card can refuse a stale edit without another read-then-write
    /// window, whether it changes a bot or a group.
    pub fn update_bot_if(
        self: &Arc<Self>,
        patch: &Value,
        check: impl FnOnce(&crate::store::BotRow) -> Result<()>,
    ) -> Result<Value> {
        self.apply_bot_patch(
            patch,
            |row| match row {
                Some(row) => check(row),
                None => Err(anyhow!("unknown bot")),
            },
            Source::Host,
        )
    }

    /// Like [`Self::update_bot_if`], but passes `None` to `check` if the target row is missing or deleted so callers
    /// can surface a domain-specific refusal (such as `Refused("stale")`).
    pub fn update_bot_or_missing_if(
        self: &Arc<Self>,
        patch: &Value,
        check: impl FnOnce(Option<&crate::store::BotRow>) -> Result<()>,
    ) -> Result<Value> {
        self.apply_bot_patch(patch, check, Source::Host)
    }

    fn apply_bot_patch(
        self: &Arc<Self>,
        patch: &Value,
        check: impl FnOnce(Option<&crate::store::BotRow>) -> Result<()>,
        source: Source,
    ) -> Result<Value> {
        let id = patch["id"].as_str().ok_or_else(|| anyhow!("id required"))?.to_owned();
        // Read, check, merge and save under one lock: a section rename in between would otherwise be written back.
        let (before, cfg, reverted) = {
            let _g = self.emit_lock.locked();
            let row = self.store.bot(&id)?.filter(|b| !b.deleted);
            check(row.as_ref())?;
            let row = row.ok_or_else(|| anyhow!("unknown bot"))?;
            let mut cfg = patch::patched(&row.config, patch)?;
            // A conversation is its two sides: they and its name aren't the user's to change.
            cfg.conversation.clone_from(&row.config.conversation);
            if cfg.conversation.is_some() {
                if cfg.members != row.config.members || cfg.name != row.config.name || !cfg.is_group() {
                    return Err(anyhow!("a conversation between two bots can't be renamed or have its bots changed"));
                }
            } else if cfg.is_group() {
                cfg.members = crate::chat::group::valid_members(&self.store, &cfg.id, &cfg.members)?;
            }
            // Only the host makes the box of threads without a bot (`chat::work::plain`).
            cfg.plain = row.config.plain;
            self.settle_config(&mut cfg, Some(&row.config))?;
            crate::agent::own_memory::settle(&mut cfg, &row.config, patch);
            self.store.save_bot(&cfg)?;
            // Noted in save order, under the save's lock; every change is noted, a form's revert alone reported.
            let flipped = cfg.backend != row.config.backend
                && super::agent_flip::reverted(&id, &row.config.backend, &cfg.backend);
            (row.config, cfg, flipped && source == Source::Form)
        };
        if cfg.backend != before.backend {
            tracing::info!(bot = %id, from = %before.backend, to = %cfg.backend, "a bot's agent changed");
        }
        projects::changed(self, &before.projects, &cfg.projects);
        if reverted {
            let properties = serde_json::Map::from_iter([("agent".to_owned(), cfg.backend.clone().into())]);
            crate::analytics::capture(self, crate::analytics::Event::BotAgentReverted, properties);
        }
        if cfg.name != before.name && !cfg.is_group() {
            crate::chat::team::conversation::renamed(self, &id);
        }
        crate::agent::project_settings::offer(self, Some(&before), &cfg);
        if let Some(open) = patch["reachableByAssistants"].as_bool() {
            crate::access::set_open_to_cloud(&self.store, &id, open)?;
            crate::access::api::applied(self);
        } else {
            crate::network::publish(self);
        }
        // A bot taken out of a group loses its group chat there.
        for gone in before.members.iter().filter(|m| !cfg.members.contains(m)) {
            self.set_remote_workspace(&crate::chat::group::chats::id(&id, gone), None);
            crate::chat::group::chats::forget(self, &id, gone);
        }
        if cfg.is_group() {
            if cfg.projects != before.projects {
                crate::chat::group::chats::group_changed(self, &cfg);
            }
            let removed: Vec<String> = before.members.iter().filter(|m| !cfg.members.contains(m)).cloned().collect();
            if cfg.projects != before.projects || cfg.remote_workspace_access != before.remote_workspace_access {
                let access = cfg.effective_remote_workspace_access();
                for member in &cfg.members {
                    let thread_id = crate::chat::group::chats::id(&id, member);
                    if let Some(mut ws) = self.remote_workspace_for(&thread_id) {
                        if cfg.projects.is_empty() || !access.is_enabled() {
                            self.set_remote_workspace(&thread_id, None);
                        } else {
                            ws.access = access;
                            self.set_remote_workspace(&thread_id, Some(ws));
                        }
                        if let Ok(Some(row)) = self.store.bot(&thread_id)
                            && !row.deleted
                        {
                            let _ = self.send_cmd(&thread_id, Cmd::Reconfigure(Box::new(row.config)));
                        }
                    }
                }
            }
            if !removed.is_empty()
                || cfg.projects != before.projects
                || cfg.remote_workspace_access != before.remote_workspace_access
                || cfg.name != before.name
                || cfg.members != before.members
            {
                crate::chat::group::sync_remote_workspaces(self, &cfg, &removed, false);
            }
        }
        if !cfg.is_group() {
            if crate::chat::memory::shared(&cfg) != crate::chat::memory::shared(&before) {
                crate::chat::memory::shared_switched(self, &cfg);
            }
            if crate::chat::memory::person(&cfg) != crate::chat::memory::person(&before) {
                crate::chat::memory::person_switched(self, &cfg);
            }
            if crate::chat::memory::on(&cfg) != crate::chat::memory::on(&before) {
                crate::chat::memory::codync_switched(self, &cfg);
            }
            if cfg.fallbacks != before.fallbacks
                || cfg.thread_agent != before.thread_agent
                || cfg.thread_fallbacks != before.thread_fallbacks
                || cfg.thread_mode != before.thread_mode
                || cfg.thread_fast_mode != before.thread_fast_mode
                || cfg.thread_compaction != before.thread_compaction
                || cfg.fast_mode != before.fast_mode
                || cfg.computer != before.computer
                || cfg.manage_team != before.manage_team
                || cfg.compaction != before.compaction
                || cfg.harness_memory != before.harness_memory
                || cfg.codync_memory != before.codync_memory
                || cfg.remember_person != before.remember_person
                || cfg.mode != before.mode
                || cfg.backend != before.backend
            {
                crate::chat::work::bot_changed(self, &cfg);
            }
            crate::chat::group::chats::follow(self, &cfg);
            self.reconfigure(&id, cfg.clone())?;
        }
        // Once every step that can fail is done, so a card is never cancelled with its messages left unsent, and after
        // the actor has its new agent, so they don't go to the one the bot left.
        let held = crate::market::agent_sign_in::agent_changed(self, &before, &cfg);
        if let Err(error) = crate::market::agent_sign_in::send_again(self, held.iter().map(String::as_str)) {
            tracing::warn!(bot = %id, error = format!("{error:#}"), "couldn't send held messages again");
        }
        self.emit_bot(&id);
        crate::usage::bots_changed(self);
        Ok(self.bot_value(&id).unwrap_or(Value::Null))
    }

    /// Hands bot `id`'s actor its saved `cfg`. A bot (not a thread) found without one gets one, reported
    /// (`bot_actor_missing`): every bot gets its actor at start or creation, and only a delete takes it away.
    fn reconfigure(self: &Arc<Self>, id: &str, cfg: BotConfig) -> Result<()> {
        if self.offer_cmd(id, Cmd::Reconfigure(Box::new(cfg))).is_ok() {
            return Ok(());
        }
        if crate::store::is_side_id(id) {
            if self.has_actor(id) {
                bail!("bot stopped");
            }
            // A resting thread has no actor on purpose: its next wake reads the saved config.
            return Ok(());
        }
        if self.start_actor(id)? {
            tracing::warn!(bot = %id, "a live bot had no actor; started it");
            crate::analytics::capture(self, crate::analytics::Event::BotActorMissing, serde_json::Map::new());
        }
        Ok(())
    }

    /// Starts live bot `id`'s actor from its saved row, under `actors`, or hands a running one that row's config
    /// (another change started it meanwhile, maybe from an older save). Whether it started one: never for a deleted
    /// bot, nor once the host stops.
    fn start_actor(self: &Arc<Self>, id: &str) -> Result<bool> {
        let _actors = self.actors.locked();
        if self.is_stopping() {
            return Ok(false);
        }
        let Some(row) = self.store.bot(id)?.filter(|row| !row.deleted) else { return Ok(false) };
        if self.has_actor(id) {
            self.send_cmd(id, Cmd::Reconfigure(Box::new(row.config)))?;
            return Ok(false);
        }
        self.spawn_bot(row.config);
        Ok(true)
    }

    pub fn delete_bot(&self, id: &str) -> Result<()> {
        // Its threads go first: they are the bot's own work (a delete that then fails has lost them). Its box goes
        // below. A group's members lose their group chats there; a member's go as it leaves its groups
        // (`leave_groups`).
        for thread in crate::chat::work::of(&self.store, id) {
            self.delete_bot(&thread.id)?;
        }
        let row = self.store.bot(id)?;
        {
            // Marked deleted before its actor stops, under the lock `start_actor` starts one under: a delete that
            // fails leaves the bot live and running, and no change starts a deleted bot again.
            let _actors = self.actors.locked();
            {
                let _g = self.emit_lock.locked();
                let rev = self.store.delete_bot(id)?;
                // No client ever listed a thread bot, so none hears it go.
                if !crate::store::is_side_id(id) {
                    let deleted = json!({"type": "bot", "rev": rev, "bot": {"id": id, "deleted": true, "rev": rev}});
                    let _ = self.events.send(deleted);
                }
            }
            self.stop_actor(id);
        }
        // The rest goes only once its row is gone: a delete that fails leaves a live bot as it was, still under its
        // ceiling, running its routines and closed to cloud assistants (#715).
        self.end_turn(id);
        self.ceilings.forget(id);
        crate::chat::group::stop(self, id);
        if let Some(group) = row.as_ref().filter(|row| row.config.is_group()) {
            crate::chat::group::sync_remote_workspaces(self, &group.config, &group.config.members, true);
            for member in &group.config.members {
                crate::chat::group::chats::forget(self, id, member);
            }
        }
        // A group chat's member lists it in `groupChats` while it works: the member goes out without it.
        let member = row.as_ref().filter(|row| row.config.is_group_chat()).and_then(|row| row.config.thread_of.clone());
        // What its project's agent settings made outside its data: its links, and Codex's trust in its folder.
        let project_settings = row.map(|row| crate::agent::project_settings::forget(self, &row.config));
        if let Err(e) = self.routines.disable_bot(&self.store, id) {
            tracing::warn!(bot = %id, error = format!("{e:#}"), "couldn't disable a deleted bot's routines");
        }
        crate::workflows::clear_bot(self, id);
        let had_rows = !crate::store::is_side_id(id)
            && crate::access::forget(&self.store, crate::access::Kind::Cloud, id).unwrap_or_else(|e| {
                tracing::warn!(bot = %id, error = format!("{e:#}"), "couldn't drop a deleted bot's access rows");
                false
            });
        self.runtime.locked().remove(id);
        if let Some(member) = member.filter(|m| self.store.bot(m).ok().flatten().is_some_and(|row| !row.deleted)) {
            self.emit_bot(&member);
        }
        self.dev_servers.forget_bot(&self.store, id);
        self.browser.forget_bot(id);
        crate::chat::work::forget(self, id);
        if had_rows {
            crate::access::api::applied(self);
        } else {
            crate::network::publish(self);
        }
        // Its shared files, artifacts and the files sent to it (a thread's, a group's) are unreachable once it is deleted.
        let folders =
            [crate::chat::files::root(id), crate::chat::artifacts::root(id), crate::chat::uploads::data_root(id)];
        let bot = id.to_owned();
        tokio::task::spawn_blocking(move || {
            if let Some(forget) = project_settings {
                forget();
            }
            crate::chat::memory::files::remove_bot(&bot);
            for folder in folders {
                if let Err(error) = std::fs::remove_dir_all(&folder)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(
                        error = format!("{error:#}"),
                        "couldn't remove a deleted bot's shared files or artifacts"
                    );
                }
            }
        });
        crate::usage::bots_changed(self);
        self.leave_groups(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A started hub with fixture bots `ids`, in a folder of its own.
    fn started(ids: &[&str]) -> (Arc<Hub>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("codync-actors-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = crate::store::Store::open(&dir.join("t.db")).expect("store");
        for id in ids {
            store.save_bot(&fixture(id, &dir)).expect("save bot");
        }
        let identity = crate::remote::identity::Identity::load_or_create(&dir).expect("identity");
        let hub = Hub::new(store, "test".into(), identity, "test".into(), 19222);
        hub.start().expect("start");
        (hub, dir)
    }

    fn fixture(id: &str, dir: &std::path::Path) -> BotConfig {
        serde_json::from_value(json!({
            "id": id, "name": id, "backend": "fixture", "command": "true", "cwd": dir, "notify": false
        }))
        .expect("bot config")
    }

    #[test]
    fn saving_a_bot_on_pi_settles_unsupported_modes_but_other_agents_keep_theirs() {
        let dir = std::env::temp_dir().join(format!("codync-pi-mode-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = crate::store::Store::open(&dir.join("t.db")).expect("store");
        let id = format!("{}{}", crate::store::THREAD_PREFIX, uuid::Uuid::new_v4());
        store.save_bot(&fixture(&id, &dir)).expect("save bot");
        let identity = crate::remote::identity::Identity::load_or_create(&dir).expect("identity");
        let hub = Hub::new(store, "test".into(), identity, "test".into(), 0);
        let mode_of = || hub.store.bot(&id).expect("read").expect("row").config.mode;

        hub.update_bot(&json!({"id": id, "backend": "claude", "mode": "acceptEdits"})).expect("claude save");
        assert_eq!(mode_of().as_deref(), Some("acceptEdits"), "claude keeps its mode");

        for old in ["medium", "session", "agent-full-access"] {
            // Switching the agent and keeping the old mode in the form (or sending it explicitly) settles it.
            hub.update_bot(&json!({"id": id, "backend": "claude", "mode": old})).expect("old agent mode");
            hub.update_bot(&json!({"id": id, "backend": "pi"})).expect("switch to pi without mode");
            assert_eq!(mode_of().as_deref(), Some("ask"), "{old} carried over without mode");
            hub.update_bot(&json!({"id": id, "backend": "pi", "mode": old})).expect("switch to pi with old mode");
            assert_eq!(mode_of().as_deref(), Some("ask"), "{old} sent in patch");
        }
        for own in ["auto", "ask", "approveAll"] {
            hub.update_bot(&json!({"id": id, "backend": "pi", "mode": own})).expect("codync mode");
            assert_eq!(mode_of().as_deref(), Some(own), "{own} is kept on pi");
        }
        // A read-only pick is protected, not silently loosened to Ask me on a save.
        for readonly in ["plan", "read-only"] {
            hub.update_bot(&json!({"id": id, "backend": "claude", "mode": readonly})).expect("read-only on claude");
            hub.update_bot(&json!({"id": id, "backend": "pi"})).expect("switch to pi without mode");
            assert_eq!(mode_of().as_deref(), Some(readonly), "{readonly} stays read-only on switch");
            hub.update_bot(&json!({"id": id, "backend": "pi", "mode": readonly})).expect("read-only on pi");
            assert_eq!(mode_of().as_deref(), Some(readonly), "{readonly} stays read-only in patch");
        }
        // Threads on Pi settle too; threads on Claude keep their own mode.
        hub.update_bot(&json!({"id": id, "threadAgent": {"backend": "pi"}, "threadMode": "medium"}))
            .expect("threads on pi");
        assert_eq!(hub.store.bot(&id).unwrap().unwrap().config.thread_mode.as_deref(), Some("ask"));
        hub.update_bot(&json!({"id": id, "threadAgent": {"backend": "pi"}, "threadMode": "plan"}))
            .expect("read-only threads on pi");
        assert_eq!(hub.store.bot(&id).unwrap().unwrap().config.thread_mode.as_deref(), Some("plan"));
        hub.update_bot(&json!({"id": id, "threadAgent": {"backend": "claude"}, "threadMode": "acceptEdits"}))
            .expect("threads on claude");
        assert_eq!(hub.store.bot(&id).unwrap().unwrap().config.thread_mode.as_deref(), Some("acceptEdits"));
        // Moving back to an agent with permission modes keeps Claude's modes as they are.
        hub.update_bot(&json!({"id": id, "backend": "claude", "mode": "agent-full-access"})).expect("claude again");
        assert_eq!(mode_of().as_deref(), Some("agent-full-access"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_resting_thread_is_changed_without_waking_it() {
        let thread = format!("{}{}", crate::store::THREAD_PREFIX, uuid::Uuid::new_v4());
        let (hub, dir) = started(&[]);
        // Saved after the start, as a thread whose task ended rests: a live row with no actor.
        hub.store.save_bot(&fixture(&thread, &dir)).expect("save thread");
        hub.update_bot(&json!({"id": thread, "name": "renamed"})).expect("a resting thread takes the change");
        assert!(!hub.has_actor(&thread), "it rests: its next wake reads the saved config");
        assert_eq!(hub.store.bot(&thread).expect("read").expect("row").config.name, "renamed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn only_a_form_save_putting_the_agent_back_is_reported() {
        let dir = std::env::temp_dir().join(format!("codync-flip-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = crate::store::Store::open(&dir.join("t.db")).expect("store");
        let (picked, form) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
        for id in [&picked, &form] {
            store.save_bot(&fixture(id, &dir)).expect("save bot");
        }
        let identity = crate::remote::identity::Identity::load_or_create(&dir).expect("identity");
        // Not started: the analytics queue stays here to be read.
        let hub = Hub::new(store, "test".into(), identity, "test".into(), 0);
        let set = |id: &str, agent: &str| json!({"id": id, "backend": agent});

        // A chat's agent pick switched back and forth is the user's own choice.
        hub.update_bot(&set(&picked, "custom")).expect("picked");
        hub.update_bot(&set(&picked, "fixture")).expect("picked back");
        // A form opened before the host's change writes the old agent back.
        hub.update_bot(&set(&form, "custom")).expect("changed");
        hub.save_bot_form(&set(&form, "fixture")).expect("stale form saved");

        let sent = crate::analytics::tests::drained(&hub);
        let reverted: Vec<_> = sent.iter().filter(|e| e["event"] == "bot_agent_reverted").collect();
        assert_eq!(reverted.len(), 1, "only the form's revert counts");
        assert_eq!(reverted[0]["properties"]["agent"], "fixture");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The store can't mark a bot deleted (a busy DB, say).
    fn refuse_deletes(dir: &std::path::Path) {
        rusqlite::Connection::open(dir.join("t.db"))
            .expect("open")
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE UPDATE OF deleted ON bots BEGIN SELECT RAISE(ABORT, 'busy'); END",
            )
            .expect("trigger");
    }

    #[tokio::test]
    async fn a_delete_that_fails_leaves_the_bot_running() {
        let id = uuid::Uuid::new_v4().to_string();
        let (hub, dir) = started(&[&id]);
        refuse_deletes(&dir);
        assert!(hub.delete_bot(&id).is_err());
        assert!(hub.has_actor(&id), "a bot that stays live keeps its actor");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_deleted_bot_is_not_started_again() {
        let id = uuid::Uuid::new_v4().to_string();
        let (hub, dir) = started(&[&id]);
        hub.delete_bot(&id).expect("deleted");
        assert!(!hub.has_actor(&id));
        // What an update that saved just before the delete does next.
        assert!(!hub.start_actor(&id).expect("nothing to start"));
        assert!(!hub.has_actor(&id), "a deleted bot gets no actor again");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A bot closed to cloud assistants, in `dir`.
    fn closed_bot(dir: &std::path::Path) -> BotConfig {
        BotConfig { reachable_by_assistants: false, ..fixture("", dir) }
    }

    fn live_bots(hub: &Hub) -> Vec<String> {
        hub.store.bots().expect("bots").into_iter().filter(|row| !row.deleted).map(|row| row.config.id).collect()
    }

    /// Bot `id`'s routines that are not deleted, as `(id, enabled)`.
    fn routines(hub: &Hub, id: &str) -> Vec<(String, bool)> {
        let listed = hub.routines.list(id);
        let routines = listed["routines"].as_array().expect("routines");
        routines.iter().map(|r| (r["id"].as_str().expect("id").to_owned(), r["enabled"] == true)).collect()
    }

    /// How many workflow steps name bot `id`.
    fn steps_of(dir: &std::path::Path, id: &str) -> i64 {
        rusqlite::Connection::open(dir.join("t.db"))
            .expect("open")
            .query_row("SELECT COUNT(*) FROM workflow_nodes WHERE bot_id = ?1", [id], |r| r.get(0))
            .expect("count")
    }

    /// A closed bot `hub` creates in `dir`, with a routine and a workflow step of its own: its id and its routine's.
    fn closed_bot_at_work(hub: &Arc<Hub>, dir: &std::path::Path) -> (String, String) {
        let id = hub.create_bot(closed_bot(dir)).expect("created")["id"].as_str().expect("id").to_owned();
        let routine = json!({"name": "Check", "instruction": "x", "triggers": [{"type": "interval", "seconds": 1800}]});
        let saved = hub.routines.save(hub, &id, &routine).expect("routine");
        let script = format!(
            "export const meta = {{ name: \"W\", description: \"\" }}\nexport default async function ({{ agent, args }}) {{\n  const a = await agent(\"{id}\", args.input);\n  return \"\"\n}}\n"
        );
        hub.workflows.create(hub, "W", None, Some(&script), None, None).expect("workflow");
        assert_eq!(steps_of(dir, &id), 1);
        (id, saved["routine"]["id"].as_str().expect("routine id").to_owned())
    }

    /// Issue #715: a closed bot's cloud rule is written before its row is saved, so a refused rule (a full table)
    /// refuses the create instead of leaving a live row without an actor.
    #[tokio::test]
    async fn a_refused_cloud_rule_refuses_the_bot() {
        use crate::access::{Level, Row, change, load};
        let (hub, dir) = started(&[]);
        change(&hub.store, |rows| {
            rows.extend((0..400).map(|i| Row::new("cloud:*", format!("other-{i}"), Level::Deny)));
            Ok(())
        })
        .expect("fill the table");

        assert!(hub.create_bot(closed_bot(&dir)).is_err(), "the table is full");
        assert_eq!(live_bots(&hub), Vec::<String>::new(), "no row saved without its actor");
        assert_eq!(load(&hub.store).len(), 400, "only the filler rows");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A closed bot gets its actor and its cloud row; a create refused before its save writes no row.
    #[tokio::test]
    async fn a_closed_bot_has_its_cloud_row_only_once_it_is_saved() {
        use crate::access::{Level, Row, load};
        let (hub, dir) = started(&[]);

        assert!(hub.create_bot_if(closed_bot(&dir), |_, _| Err(anyhow!("refused"))).is_err());
        assert_eq!(live_bots(&hub), Vec::<String>::new());
        assert_eq!(load(&hub.store), vec![]);

        let id = hub.create_bot(closed_bot(&dir)).expect("created")["id"].as_str().expect("id").to_owned();
        assert!(hub.has_actor(&id));
        assert_eq!(load(&hub.store), vec![Row::new("cloud:*", id, Level::Deny)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Issue #715: a delete that fails leaves the bot as it was: closed to cloud assistants, under its ceiling, its
    /// routine running and its workflow step assigned.
    #[tokio::test]
    async fn a_delete_that_fails_keeps_the_bot_as_it_was() {
        use crate::access::{Level, Row, load};
        let (hub, dir) = started(&[]);
        let (id, routine) = closed_bot_at_work(&hub, &dir);
        hub.ceilings.set(&id, codync_network::Access::Ask);
        refuse_deletes(&dir);

        assert!(hub.delete_bot(&id).is_err());
        assert!(hub.has_actor(&id));
        assert_eq!(load(&hub.store), vec![Row::new("cloud:*", id.clone(), Level::Deny)], "still closed to the cloud");
        assert!(hub.ceilings.holds(&id), "still under its ceiling");
        assert_eq!(routines(&hub, &id), vec![(routine, true)], "its routine still runs");
        assert_eq!(steps_of(&dir, &id), 1, "its workflow step still names it");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A delete that works takes the bot's routines, workflow steps, ceiling and cloud row with it.
    #[tokio::test]
    async fn a_deleted_bot_leaves_no_routines_steps_or_cloud_row() {
        let (hub, dir) = started(&[]);
        let (id, _) = closed_bot_at_work(&hub, &dir);
        hub.ceilings.set(&id, codync_network::Access::Ask);

        hub.delete_bot(&id).expect("deleted");
        assert_eq!(crate::access::load(&hub.store), vec![]);
        assert!(!hub.ceilings.holds(&id));
        assert_eq!(routines(&hub, &id), vec![]);
        assert_eq!(steps_of(&dir, &id), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A check that refuses under the save lock leaves no bot behind: the caller saw a card, not a half create.
    #[test]
    fn a_create_whose_check_refuses_saves_nothing() {
        use crate::remote::identity::Identity;
        use crate::store::Store;
        let dir = std::env::temp_dir().join(format!("codync-create-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let hub = Hub::new(store, "create-test".into(), Identity::load_or_create(&dir).unwrap(), "test".into(), 0);
        let member: BotConfig = serde_json::from_value(json!({
            "id": "a", "name": "Alice", "backend": "claude", "cwd": "/tmp",
        }))
        .unwrap();
        hub.store.save_bot(&member).unwrap();
        let crew: BotConfig = serde_json::from_value(json!({
            "id": "", "name": "Crew", "kind": "group", "members": ["a"],
        }))
        .unwrap();

        let error = hub
            .create_bot_if(crew.clone(), |_, _| {
                Err(anyhow!("a member of the group was removed while your card was up"))
            })
            .unwrap_err();
        assert!(error.to_string().contains("was removed"), "{error}");
        assert!(hub.store.bots().unwrap().iter().all(|r| r.config.name != "Crew"), "nothing was saved");
        assert!(hub.create_bot(crew).is_ok(), "and the same create without that check still works");
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A delete landing in the lock window is visible against the original roster, not the normalized
    /// one `valid_members` would have already shortened before the check ran.
    #[test]
    fn a_member_deleted_in_the_create_lock_is_seen_in_the_original_roster() {
        use crate::remote::identity::Identity;
        use crate::store::Store;
        use anyhow::bail;
        let dir = std::env::temp_dir().join(format!("codync-create-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let hub = Hub::new(store, "create-test".into(), Identity::load_or_create(&dir).unwrap(), "test".into(), 0);
        for id in ["a", "b"] {
            let member: BotConfig = serde_json::from_value(json!({
                "id": id, "name": id, "backend": "claude", "cwd": "/tmp",
            }))
            .unwrap();
            hub.store.save_bot(&member).unwrap();
        }
        let crew: BotConfig = serde_json::from_value(json!({
            "id": "", "name": "Crew", "kind": "group", "members": ["a", "b"],
        }))
        .unwrap();
        let checking = hub.clone();
        let error = hub
            .create_bot_if(crew.clone(), move |_, requested| {
                assert_eq!(requested, &["a".to_owned(), "b".to_owned()], "the check gets the original roster");
                checking.store.delete_bot("b")?;
                let kept = crate::chat::group::valid_members(&checking.store, "", requested)?;
                if kept.len() != requested.len() {
                    bail!("a member of the group was removed while your card was up");
                }
                Ok(())
            })
            .unwrap_err();
        assert!(error.to_string().contains("was removed"), "{error}");
        assert!(hub.store.bots().unwrap().iter().all(|r| r.config.name != "Crew"), "nothing was saved");
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_deleted_bot_stops_its_browser_and_clears_lock_and_sessions() {
        use crate::browser::BrowserError;
        use crate::browser::cdp::mock_cdp::MockCdp;
        use crate::browser::lock::BrowserLockState;
        use crate::browser::manager::{BrowserLauncher, LaunchedBrowser};
        use crate::browser::policy::DnsResolver;
        use std::future::Future;
        use std::net::IpAddr;
        use std::path::Path;
        use std::pin::Pin;

        struct BotBrowserLauncher;
        impl BrowserLauncher for BotBrowserLauncher {
            fn available_binary(&self) -> Option<String> {
                Some("/mock/chrome".to_owned())
            }
            fn launch<'a>(
                &'a self,
                _bot_id: &'a str,
                _profile_dir: &'a Path,
            ) -> Pin<Box<dyn Future<Output = Result<LaunchedBrowser, BrowserError>> + Send + 'a>> {
                Box::pin(async move {
                    let mock = MockCdp::start().await;
                    let (port, path) = (mock.port(), mock.ws_path().to_owned());
                    std::mem::forget(mock);
                    Ok(LaunchedBrowser { cdp_port: port, ws_path: path, child: None })
                })
            }
        }
        struct BotBrowserDns;
        impl DnsResolver for BotBrowserDns {
            fn resolve<'a>(
                &'a self,
                _host: &'a str,
                _port: u16,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<IpAddr>, BrowserError>> + Send + 'a>> {
                Box::pin(async move { Ok(vec!["93.184.216.34".parse().unwrap()]) })
            }
        }

        let id = uuid::Uuid::new_v4().to_string();
        let (hub, dir) = started(&[&id]);
        hub.browser.set_test_deps(Arc::new(BotBrowserLauncher), Arc::new(BotBrowserDns));

        let opened = hub.browser.open_session(&id, "local", None, None, None).await.unwrap();
        hub.browser.takeover(None, &id, &opened.session_id, "local", true, false).await.unwrap();
        assert!(hub.browser.status(&id, "local").running);
        assert_eq!(hub.browser.lock_state(&id).as_wire(), "humanTakeover");

        // A failed delete keeps the bot's browser running.
        refuse_deletes(&dir);
        assert!(hub.delete_bot(&id).is_err());
        assert!(hub.browser.status(&id, "local").running);

        // Drop the trigger so delete_bot succeeds and tears down browser, session, and takeover lock.
        rusqlite::Connection::open(dir.join("t.db"))
            .expect("open")
            .execute_batch("DROP TRIGGER refuse")
            .expect("drop trigger");
        hub.delete_bot(&id).expect("deleted");
        assert!(!hub.browser.status(&id, "local").running);
        assert_eq!(hub.browser.lock_state(&id), BrowserLockState::Idle);
        assert!(matches!(hub.browser.close(&opened.session_id, "local", false).await, Err(BrowserError::NotFound(_))));
        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }
}
