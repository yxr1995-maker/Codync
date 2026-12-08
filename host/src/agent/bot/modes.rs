//! Keeps each live session in the bot's mode (`BotConfig::mode`, see `codync_agent::modes`): set once per session, and
//! again after the user picks another, a running turn's session at once (none: the mode the session opened in). The
//! agent may leave it during the session (Plan, once the plan is approved; Auto, on a model without it), and that
//! stands until the next session.
//! Asked for Auto, an agent without it keeps its own mode (one no freer than Auto) and Codync asks about whatever it
//! asks. An agent that lacks the bot's mode runs in its freest mode that is no freer than it (`Modes::stand_in`), with
//! a notice; with none, or refused, the turn doesn't start (on a fallback step, it moves on to the bot's next agent).
//! A turn a network rule holds to a ceiling runs in a mode no freer than it (`sync_mode_under`), and the bot's own
//! comes back before its next turn.

use super::Actor;
use super::fast_mode::Listing;
use crate::hub::Hub;
use crate::store::BotConfig;
use anyhow::{Result, anyhow, bail};
use codync_agent::acp;
use codync_agent::modes::{Ceiling, Mode, Modes, Switch, switch};
use serde_json::{Value, json};
use std::time::Duration;

/// Whether the bot's own setup still permits a Turbo process. A ceiling set by the next queued turn is as much a
/// boundary as the bot's mode: the flag can only run while this computer allows automatic approval for this bot.
pub(super) fn turbo_process_allowed(cfg: &BotConfig, hub: &Hub) -> bool {
    cfg.backend == "antigravity"
        && codync_agent::turbo::is_mode(cfg.mode.as_deref())
        && cfg.command.as_deref().is_none_or(|command| command.trim().is_empty())
        && hub.ceilings.allows_automatic_approval(&cfg.id)
}

/// Whether a running or new process should carry Turbo's launch flag. A process that already has it keeps it while
/// the mode and ceiling still allow it; one without it only asks for a restart when the official CLI can actually
/// provide it, so a registry fallback under an Allow turn doesn't restart on every turn.
pub(super) fn turbo_process_wanted(cfg: &BotConfig, hub: &Hub, current: bool) -> bool {
    turbo_process_allowed(cfg, hub) && (current || codync_agent::backends::antigravity::cli().is_some())
}

/// Whether a mode change crosses Turbo's launch boundary, which needs a new process but keeps the session.
pub(super) fn crosses_turbo(before: Option<&str>, after: Option<&str>) -> bool {
    codync_agent::turbo::is_mode(before) != codync_agent::turbo::is_mode(after)
}

/// How long a running turn's switch to a mode the user just picked may hold the actor (`Actor::mode_changed`).
const MID_TURN_SWITCH: Duration = Duration::from_secs(10);

/// The mode a network rule holds a turn to: `Allow` and `Deny` hold none (a denied sender gets no turn).
fn ceiling(access: codync_network::Access) -> Option<Ceiling> {
    match access {
        codync_network::Access::Ask => Some(Ceiling::Ask),
        codync_network::Access::Auto => Some(Ceiling::Auto),
        codync_network::Access::Allow | codync_network::Access::Deny => None,
    }
}

impl Actor {
    /// Records the session's modes from an agent answer or a `config_option_update`; the one it opened in stays.
    pub(super) fn note_modes(&mut self, sid: &str, options: &Value) {
        let Some(conn) = self.conn.as_mut() else { return };
        if let Some(mut modes) = Modes::from_session(options, &self.cfg.backend) {
            if let Some(known) = conn.modes.get(sid) {
                modes.opening.clone_from(&known.opening);
                modes.lowered_from.clone_from(&known.lowered_from);
            }
            if codync_agent::turbo::is_mode(self.cfg.mode.as_deref())
                && conn.turbo
                && turbo_process_allowed(&self.cfg, &self.hub)
            {
                modes.current = Some(codync_agent::turbo::TURBO.into());
            }
            conn.modes.insert(sid.to_owned(), modes);
        }
    }

    /// The session is in mode `id` now: a `current_mode_update`, or a switch the agent answered without its modes.
    pub(super) fn note_current_mode(&mut self, sid: &str, id: Option<&str>) {
        if let Some(modes) = self.conn.as_mut().and_then(|c| c.modes.get_mut(sid)) {
            modes.current = id.map(str::to_owned);
        }
        // A plan thread's agent that leaves the mode it was held in is put back.
        if self.cfg.plan && self.plan_mode.as_deref().is_some_and(|held| Some(held) != id) && !self.plan_mode_left {
            self.plan_mode_left = true;
            let properties = json!({"agent": self.cfg.backend});
            crate::analytics::capture(
                &self.hub,
                crate::analytics::Event::PlanModeRestored,
                properties.as_object().cloned().unwrap_or_default(),
            );
        }
    }

    /// Puts a plan thread's running turn back in the mode it is held in, if its agent left it.
    pub(super) async fn hold_plan_mode(&mut self) {
        if !std::mem::take(&mut self.plan_mode_left) {
            return;
        }
        let Some(sid) = self.turn_session.clone() else { return };
        if let Err(error) = self.sync_plan_mode(&sid).await {
            tracing::warn!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't hold a plan thread's mode");
        }
    }

    /// A plan thread's session runs in its agent's read-only mode, else its asking mode, before every turn
    /// (`chat::work::plan`): never the bot's. An agent that can't be held where the thread works (in the user's own
    /// folder: a fallback, or one switched to) doesn't take the turn; on a fallback step, the next one may.
    async fn sync_plan_mode(&mut self, sid: &str) -> Result<()> {
        let name = crate::agent::fallback::name(&self.cfg.backend);
        if !crate::chat::work::plan::holdable(&self.cfg) {
            let message =
                format!("{name} can't be held read only in this folder, so this plan thread's turn didn't start.");
            return Err(acp::Failure::error(acp::FailureKind::ModeMissing, message));
        }
        let Some(conn) = self.conn.as_ref() else { return Ok(()) };
        let listed = conn.modes.get(sid);
        let mode = listed
            .and_then(|m| m.under(None, Ceiling::ReadOnly))
            .or_else(|| listed.and_then(|m| m.under(None, Ceiling::Ask)))
            .cloned();
        let Some(mode) = mode else {
            // An agent with no mode careful enough works only on a copy (`codync_agent::readonly`); in place, the
            // agent crate's table says it asks before everything in the mode it opens in.
            self.plan_mode = None;
            return Ok(());
        };
        self.plan_mode = Some(mode.id.clone());
        let current = listed.and_then(|m| m.current.as_deref());
        if current != Some(mode.id.as_str()) {
            let config = listed.and_then(|m| m.config_id.clone());
            self.set_session_mode(sid, config, &mode).await.map_err(|e| {
                e.context(format!("Couldn't switch {name} to {}, so this plan thread's turn didn't start", mode.name))
            })?;
        }
        Ok(())
    }

    /// Switches a live session to the bot's mode before its turn, once per session. An agent lacking it runs in its
    /// stand-in, with a notice: the bot never works more freely than the mode the user picked. Without a stand-in, or
    /// refused, the turn fails; on a fallback step as a `ModeMissing` failure, so the turn moves on to the next agent.
    pub(super) async fn sync_mode(&mut self, sid: &str) -> Result<()> {
        if self.cfg.plan {
            self.plan_mode_left = false;
            return self.sync_plan_mode(sid).await;
        }
        // Turbo is a launch flag: there is no ACP mode of that name to switch to. The flag is only valid while the
        // bot's own mode and this turn's ceiling still allow automatic approval. A process that reached this point
        // with the flag under a tighter ceiling is a permission boundary that must not be reused: fail closed and
        // let the turn's session setup retire it and open a restricted one.
        if codync_agent::turbo::is_mode(self.cfg.mode.as_deref()) {
            if self.conn.as_ref().is_some_and(|c| c.turbo) && !turbo_process_allowed(&self.cfg, &self.hub) {
                bail!("Turbo is not allowed for this turn; the running process must be retired first");
            }
            if self.conn.as_ref().is_some_and(|c| c.turbo) {
                self.note_current_mode(sid, Some(codync_agent::turbo::TURBO));
                self.mode_synced(sid);
                return Ok(());
            }
            // A ceiling that holds the bot to Auto or Ask runs in that agent mode. The bot's own Turbo setting
            // comes back on a later unrestricted turn, when a new process can carry the flag.
            if let Some(ceiling) = ceiling(self.hub.ceilings.access(&self.cfg.id)) {
                return self.sync_mode_under(sid, ceiling).await;
            }
            // Only Antigravity enforces Turbo via the official CLI launch flag; other backends (such as a Codex
            // threadAgent or fallback step inheriting mode = "turbo") fall through to cross-backend Modes::stand_in.
            if self.cfg.backend == "antigravity" {
                bail!("Turbo needs the official Antigravity CLI and permission from this computer's network rules");
            }
        }
        if let Some(ceiling) = ceiling(self.hub.ceilings.access(&self.cfg.id)) {
            return self.sync_mode_under(sid, ceiling).await;
        }
        let Some(conn) = self.conn.as_ref() else { return Ok(()) };
        if conn.mode_set.contains(sid) {
            return Ok(());
        }
        let wanted = self.cfg.mode.clone();
        let on_fallback = self.step().is_some_and(|s| s > 0);
        let (config, modes_current, switch_target) = {
            let modes = conn.modes.get(sid);
            (
                modes.and_then(|m| m.config_id.clone()),
                modes.and_then(|m| m.current.as_deref()),
                switch(modes, wanted.as_deref()),
            )
        };
        // The mode to switch to, and the notice a stand-in posts once the agent is in it.
        let (mode, stand_in) = match switch_target {
            Switch::Stay => {
                self.mode_synced(sid);
                return Ok(());
            }
            Switch::To(mode) => (mode.clone(), None),
            Switch::StandIn(mode) => {
                let notice = format!(
                    "{} doesn't have {}, the mode this bot works in; it runs this bot as {} instead.",
                    crate::agent::fallback::name(&self.cfg.backend),
                    wanted.as_deref().unwrap_or_default(),
                    mode.name
                );
                (mode.clone(), Some(notice))
            }
            Switch::Missing => {
                let message = format!(
                    "{} doesn't have {}, the mode this bot works in, so this turn didn't start. Pick another under \
                     Permissions (Auto carries over to every agent that has one).",
                    crate::agent::fallback::name(&self.cfg.backend),
                    wanted.as_deref().unwrap_or_default()
                );
                if on_fallback {
                    return Err(acp::Failure::error(acp::FailureKind::ModeMissing, message));
                }
                bail!(message);
            }
        };
        if modes_current != Some(mode.id.as_str())
            && let Err(e) = self.set_session_mode(sid, config, &mode).await
        {
            let message = format!("Couldn't switch the agent to {}, the mode this bot works in", mode.name);
            // Refused on a fallback step: the next agent may have it.
            if on_fallback && crate::agent::fallback::reason::of(&e).is_none() {
                return Err(acp::Failure::error(acp::FailureKind::ModeMissing, format!("{message}: {e:#}")));
            }
            return Err(e.context(format!("{message}, so this turn didn't start")));
        }
        if let Some(notice) = stand_in {
            self.notice(&notice, super::NoticeStyle::Info);
        }
        self.mode_synced(sid);
        Ok(())
    }

    /// Asks the agent to put session `sid` in `mode` (through the `config` option where it has one) and records it.
    async fn set_session_mode(&mut self, sid: &str, config: Option<String>, mode: &Mode) -> Result<()> {
        // Turbo is a launch flag; sending it as an ACP mode is invalid and would not change permissions.
        if codync_agent::turbo::is_mode(Some(&mode.id)) {
            bail!("turbo is a launch flag, not an ACP session mode");
        }
        let (method, params) = match config {
            Some(config) => {
                ("session/set_config_option", json!({"sessionId": sid, "configId": config, "value": mode.id}))
            }
            None => ("session/set_mode", json!({"sessionId": sid, "modeId": mode.id})),
        };
        let answer = self.session_request(method, params).await?;
        self.note_current_mode(sid, Some(&mode.id));
        self.note_options(sid, &answer, Listing::Update);
        Ok(())
    }

    /// Session `sid` is in the bot's mode: nothing to switch until the user picks another, or a ceiling lowers it.
    fn mode_synced(&mut self, sid: &str) {
        let Some(conn) = self.conn.as_mut() else { return };
        conn.mode_set.insert(sid.to_owned());
        if let Some(modes) = conn.modes.get_mut(sid) {
            modes.lowered_from = None;
        }
    }

    /// A turn under a ceiling runs in a mode no freer than it, whatever the bot's: under a ceiling nothing is
    /// approved for it, and a freer mode sends fewer requests to the user. The bot's own mode comes back
    /// before its next turn. An agent with no such mode for Auto works under its asking mode instead (every request a
    /// card); one without a mode careful enough for Ask either (or that lists none, so how freely it works can't be
    /// told) doesn't take the turn: its current mode may approve tools by itself (Goose's `auto`).
    async fn sync_mode_under(&mut self, sid: &str, ceiling: Ceiling) -> Result<()> {
        let wanted =
            if codync_agent::turbo::is_mode(self.cfg.mode.as_deref()) { None } else { self.cfg.mode.as_deref() };
        let Some(conn) = self.conn.as_mut() else { return Ok(()) };
        conn.mode_set.remove(sid);
        let listed = conn.modes.get(sid);
        let fits = listed.and_then(|m| m.under(wanted, ceiling)).cloned();
        // Held to Auto without a mode for it: the agent's asking mode, never its current one, which may approve
        // tools by itself.
        let asks = match (&fits, ceiling) {
            (None, Ceiling::Auto) => listed.and_then(|m| m.under(wanted, Ceiling::Ask)).cloned(),
            _ => None,
        };
        let as_ask = asks.is_some();
        let name = crate::agent::fallback::name(&self.cfg.backend);
        let Some(mode) = fits.or(asks) else {
            crate::analytics::network_failed(&self.hub, crate::analytics::NetworkStage::Ceiling);
            bail!(
                "{name} has no mode careful enough for what this computer's network rules allow the sender, so \
                 this bot didn't work on its message"
            );
        };
        if as_ask {
            self.notice(
                &format!(
                    "{name} has no mode careful enough for Auto, so every request in this turn is an approval card."
                ),
                super::NoticeStyle::Info,
            );
        }
        let Some(modes) = self.conn.as_mut().and_then(|c| c.modes.get_mut(sid)) else { return Ok(()) };
        if modes.current.as_deref() == Some(mode.id.as_str()) {
            return Ok(());
        }
        if modes.lowered_from.is_none() {
            modes.lowered_from.clone_from(&modes.current);
        }
        let config = modes.config_id.clone();
        self.set_session_mode(sid, config, &mode)
            .await
            .map_err(|e| e.context(format!("Couldn't switch the agent to {}, so this turn didn't start", mode.name)))
    }

    /// The user picked another mode: the running turn's session switches now, so what the turn still does is asked
    /// about as the new mode says (agents apply it to their next tool call; one that can't keeps its mode until the
    /// turn ends), and every other live session before its next turn. A switch that fails, or that the agent doesn't
    /// answer within [`MID_TURN_SWITCH`] (the actor, Stop and the turn's cards included, waits on it no longer; the
    /// agent keeps running), is tried again before the next turn.
    pub(super) async fn mode_changed(&mut self) {
        let Some(conn) = self.conn.as_mut() else { return };
        conn.mode_set.clear();
        let Some(sid) = self.turn_session.clone().filter(|_| self.turn.is_some()) else { return };
        let switched = tokio::time::timeout(MID_TURN_SWITCH, self.sync_mode(&sid)).await;
        let switched = switched.unwrap_or_else(|_| Err(anyhow!("no answer within {}s", MID_TURN_SWITCH.as_secs())));
        if let Err(error) = switched {
            tracing::warn!(bot = %self.cfg.id, error = format!("{error:#}"), "couldn't switch the running turn's mode");
            crate::analytics::approvals_sync_failed(&self.hub, crate::analytics::ApprovalsStage::Switch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codync_network::Access;

    #[test]
    fn a_network_rule_holds_a_turn_to_ask_or_auto() {
        assert_eq!(ceiling(Access::Ask), Some(Ceiling::Ask));
        assert_eq!(ceiling(Access::Auto), Some(Ceiling::Auto));
        assert_eq!(ceiling(Access::Allow), None);
        assert_eq!(ceiling(Access::Deny), None);
    }

    #[test]
    fn turbo_switch_is_a_process_boundary_but_native_modes_are_not() {
        assert!(crosses_turbo(None, Some(codync_agent::turbo::TURBO)));
        assert!(crosses_turbo(Some("acceptEdits"), Some(codync_agent::turbo::TURBO)));
        assert!(crosses_turbo(Some(codync_agent::turbo::TURBO), Some("default")));
        assert!(!crosses_turbo(Some("default"), Some("accept-edits")));
        assert!(!crosses_turbo(Some(codync_agent::turbo::TURBO), Some(codync_agent::turbo::TURBO)));
    }

    #[tokio::test]
    async fn a_turbo_process_under_a_tighter_ceiling_fails_closed() {
        crate::agent::init_runtime();
        let mut fixture = crate::agent::bot::test_support::turbo_test_actor(
            crate::chat::calls::context::tests::hub(),
            crate::agent::bot::test_support::turbo_cfg_for_modes(),
            std::path::Path::new("/tmp"),
            Access::Ask,
            true,
        )
        .await;
        let error =
            fixture.actor.sync_mode("s1").await.expect_err("a live Turbo process must not be trusted under Ask");
        assert!(format!("{error:#}").contains("must be retired"));
        let log = std::fs::read_to_string(&fixture.log).expect("read ACP log");
        assert!(!log.contains("session/prompt"), "no prompt may reach the Turbo process");
    }

    fn codex_modes_json() -> Value {
        json!({"configOptions": [{"id": "mode", "category": "mode", "type": "select", "currentValue": "agent", "options": [
            {"value": "read-only", "name": "Read-only"},
            {"value": "agent", "name": "Auto review"},
            {"value": "agent-full-access", "name": "Full access"}
        ]}]})
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_antigravity_backend_with_turbo_mode_falls_back_to_stand_in_under_allow() {
        crate::agent::init_runtime();
        let dir = std::env::temp_dir().join(format!("codync-modes-turbo-standin-{}", uuid::Uuid::new_v4()));
        let hub = crate::chat::calls::context::tests::hub();
        let mut cfg = crate::chat::calls::context::tests::bot("codex-turbo-thread", "Codex Thread", &dir.to_string_lossy());
        cfg.backend = "codex".into();
        cfg.command = None;
        cfg.mode = Some(codync_agent::turbo::TURBO.into());
        hub.store.save_bot(&cfg).expect("save bot");

        let mut fixture =
            crate::agent::bot::test_support::turbo_test_actor(hub.clone(), cfg, &dir, Access::Allow, false).await;
        fixture.actor.note_modes("s1", &codex_modes_json());
        fixture
            .actor
            .sync_mode("s1")
            .await
            .expect("codex with inherited turbo mode stands in as agent-full-access under Allow");

        let conn = fixture.actor.conn.as_ref().expect("connection present");
        assert_eq!(conn.modes.get("s1").and_then(|m| m.current.as_deref()), Some("agent-full-access"));
        assert!(conn.mode_set.contains("s1"));

        let log = std::fs::read_to_string(&fixture.log).expect("read ACP log");
        let switched = log
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|call| {
                call["method"] == "session/set_config_option"
                    && call["params"]["configId"] == "mode"
                    && call["params"]["value"] == "agent-full-access"
                    && call["turbo"] == false
            });
        assert!(switched, "expected session/set_config_option to switch to agent-full-access: {log}");

        let history = hub.store.history("codex-turbo-thread", i64::MAX, 10).expect("read history");
        let has_notice = history.iter().any(|entry| {
            entry.data["text"]
                .as_str()
                .is_some_and(|t| t.contains("doesn't have turbo, the mode this bot works in; it runs this bot as Full access instead."))
        });
        assert!(has_notice, "expected stand-in notice in history: {history:?}");

        drop(fixture);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_antigravity_backend_with_turbo_mode_respects_network_ceiling() {
        crate::agent::init_runtime();
        for (access, expected) in [(Access::Ask, "read-only"), (Access::Auto, "agent")] {
            let dir = std::env::temp_dir().join(format!("codync-modes-turbo-ceiling-{}", uuid::Uuid::new_v4()));
            let hub = crate::chat::calls::context::tests::hub();
            let mut cfg = crate::chat::calls::context::tests::bot(
                "codex-turbo-ceiling",
                "Codex Ceiling",
                &dir.to_string_lossy(),
            );
            cfg.backend = "codex".into();
            cfg.command = None;
            cfg.mode = Some(codync_agent::turbo::TURBO.into());
            hub.store.save_bot(&cfg).expect("save bot");

            let mut fixture =
                crate::agent::bot::test_support::turbo_test_actor(hub.clone(), cfg, &dir, access, false).await;
            fixture.actor.note_modes("s1", &codex_modes_json());
            fixture.actor.sync_mode("s1").await.expect("ceiling mode sync succeeds");

            let conn = fixture.actor.conn.as_ref().expect("connection present");
            assert_eq!(
                conn.modes.get("s1").and_then(|m| m.current.as_deref()),
                Some(expected),
                "access {access:?} must hold codex to {expected}"
            );

            drop(fixture);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_without_turbo_process_still_rejects_under_allow() {
        crate::agent::init_runtime();
        for command in [None, Some("custom-agy".to_owned())] {
            let dir = std::env::temp_dir().join(format!("codync-modes-agy-reject-{}", uuid::Uuid::new_v4()));
            let hub = crate::chat::calls::context::tests::hub();
            let mut cfg = crate::agent::bot::test_support::turbo_cfg_for_modes();
            cfg.command = command;

            let mut fixture =
                crate::agent::bot::test_support::turbo_test_actor(hub, cfg, &dir, Access::Allow, false).await;
            let error = fixture
                .actor
                .sync_mode("s1")
                .await
                .expect_err("antigravity without an official turbo process must still reject under Allow");
            assert!(
                format!("{error:#}").contains("Turbo needs the official Antigravity CLI"),
                "unexpected error: {error:#}"
            );

            drop(fixture);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
