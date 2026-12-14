//! Per-bot concurrency lock and human takeover state machine.

use super::BrowserError;
use super::policy::sanitize_url_for_log;
use crate::LockExt;
use crate::agent::bot::Cmd;
use crate::hub::Hub;
use crate::prompt::{Element, Tag};
use crate::store::{EntryKind, Lane};
use anyhow::anyhow;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Exclusive control state for a bot's isolated browser instance.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BrowserLockState {
    #[default]
    Idle,
    #[cfg_attr(not(test), expect(dead_code, reason = "wired by upcoming bot browser MCP tool phase"))]
    BotActive {
        turn_id: String,
    },
    HumanTakeover {
        session_id: String,
        device_key: String,
    },
}

impl BrowserLockState {
    /// Wire representation matching the frozen RPC & stream contract.
    pub fn as_wire(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::BotActive { .. } => "botActive",
            Self::HumanTakeover { .. } => "humanTakeover",
        }
    }
}

/// Thread-safe lock table keyed by `bot_id`.
#[derive(Default)]
pub struct BrowserLockTable {
    states: Mutex<HashMap<String, BrowserLockState>>,
}

impl BrowserLockTable {
    /// Current lock state for `bot_id`.
    pub fn state(&self, bot_id: &str) -> BrowserLockState {
        self.states.locked().get(bot_id).cloned().unwrap_or_default()
    }

    /// Acquires exclusive browser control for a bot turn; fails while human takeover or another turn holds the lock.
    #[cfg_attr(not(test), expect(dead_code, reason = "wired by upcoming bot browser MCP tool phase"))]
    pub fn acquire_bot(&self, bot_id: &str, turn_id: &str) -> Result<(), BrowserError> {
        if turn_id.trim().is_empty() {
            return Err(BrowserError::BadRequest("turn_id must not be empty".into()));
        }
        let mut guard = self.states.locked();
        match guard.get(bot_id) {
            None | Some(BrowserLockState::Idle) => {
                guard.insert(bot_id.to_owned(), BrowserLockState::BotActive { turn_id: turn_id.to_owned() });
                Ok(())
            }
            Some(BrowserLockState::BotActive { turn_id: current }) if current == turn_id => Ok(()),
            Some(BrowserLockState::BotActive { .. }) => {
                Err(BrowserError::Conflict("browser is currently held by another bot turn".into()))
            }
            Some(BrowserLockState::HumanTakeover { .. }) => {
                Err(BrowserError::Conflict("user has taken over the browser; wait until they hand control back".into()))
            }
        }
    }

    /// Releases bot-held browser control (at turn end or `NeedsYou`). Never clears a human takeover.
    pub fn release_bot(&self, bot_id: &str, turn_id: Option<&str>) -> bool {
        let mut guard = self.states.locked();
        let should_release = match guard.get(bot_id) {
            Some(BrowserLockState::BotActive { turn_id: current }) => turn_id.is_none_or(|id| id == current),
            _ => false,
        };
        if should_release {
            guard.remove(bot_id);
        }
        should_release
    }

    /// Transitions `bot_id` into `HumanTakeover` owned by `(session_id, device_key)`.
    pub fn enter_takeover(
        &self,
        bot_id: &str,
        session_id: &str,
        device_key: &str,
    ) -> Result<BrowserLockState, BrowserError> {
        let mut guard = self.states.locked();
        if let Some(BrowserLockState::HumanTakeover { session_id: current_sid, device_key: current_dk }) =
            guard.get(bot_id)
        {
            if current_sid == session_id && current_dk == device_key {
                return Ok(BrowserLockState::HumanTakeover {
                    session_id: current_sid.clone(),
                    device_key: current_dk.clone(),
                });
            }
            if current_dk != device_key {
                return Err(BrowserError::Forbidden("another device currently holds browser takeover".into()));
            }
            return Err(BrowserError::Conflict("another browser session currently holds takeover".into()));
        }
        let next =
            BrowserLockState::HumanTakeover { session_id: session_id.to_owned(), device_key: device_key.to_owned() };
        guard.insert(bot_id.to_owned(), next.clone());
        Ok(next)
    }

    /// Releases `HumanTakeover` when owned by `(session_id, device_key)`. Returns `Ok(true)` if takeover was active.
    pub fn exit_takeover(&self, bot_id: &str, session_id: &str, device_key: &str) -> Result<bool, BrowserError> {
        let mut guard = self.states.locked();
        match guard.get(bot_id) {
            Some(BrowserLockState::HumanTakeover { session_id: current_sid, device_key: current_dk }) => {
                if current_sid != session_id || current_dk != device_key {
                    if current_dk != device_key {
                        return Err(BrowserError::Forbidden("only the device holding takeover can release it".into()));
                    }
                    return Err(BrowserError::Conflict("takeover is held by another session".into()));
                }
                guard.remove(bot_id);
                Ok(true)
            }
            None | Some(BrowserLockState::Idle | BrowserLockState::BotActive { .. }) => Ok(false),
        }
    }

    /// Verifies that an interactive human action (`navigate`, `input`, `resize`) may proceed for `(session_id, device_key)`.
    pub fn check_human_action_allowed(
        &self,
        bot_id: &str,
        session_id: &str,
        device_key: &str,
    ) -> Result<(), BrowserError> {
        let guard = self.states.locked();
        match guard.get(bot_id) {
            None | Some(BrowserLockState::Idle) => Ok(()),
            Some(BrowserLockState::HumanTakeover { session_id: current_sid, device_key: current_dk }) => {
                if current_sid == session_id && current_dk == device_key {
                    Ok(())
                } else if current_dk != device_key {
                    Err(BrowserError::Forbidden("another device holds takeover of this browser".into()))
                } else {
                    Err(BrowserError::Conflict("another session holds takeover of this browser".into()))
                }
            }
            Some(BrowserLockState::BotActive { .. }) => {
                Err(BrowserError::Conflict("bot is currently controlling this browser; take over first".into()))
            }
        }
    }

    /// Clears `HumanTakeover` if held by `session_id` (used when closing or reaping a session).
    pub fn clear_for_session(&self, bot_id: &str, session_id: &str) -> bool {
        let mut guard = self.states.locked();
        let matches = matches!(
            guard.get(bot_id),
            Some(BrowserLockState::HumanTakeover { session_id: current_sid, .. }) if current_sid == session_id
        );
        if matches {
            guard.remove(bot_id);
        }
        matches
    }

    /// Clears any lock entry for `bot_id` (used when stopping the browser process).
    pub fn clear_bot(&self, bot_id: &str) {
        self.states.locked().remove(bot_id);
    }

    /// Returns distinct device keys currently holding `HumanTakeover`.
    pub fn takeover_device_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .states
            .locked()
            .values()
            .filter_map(|state| match state {
                BrowserLockState::HumanTakeover { device_key, .. } => Some(device_key.clone()),
                BrowserLockState::Idle | BrowserLockState::BotActive { .. } => None,
            })
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// Releases all `HumanTakeover` locks owned by `device_key`, returning affected `bot_id`s.
    pub fn release_takeover_for_device(&self, device_key: &str) -> Vec<String> {
        let mut guard = self.states.locked();
        let bots: Vec<String> = guard
            .iter()
            .filter_map(|(bot_id, state)| match state {
                BrowserLockState::HumanTakeover { device_key: dk, .. } if dk == device_key => Some(bot_id.clone()),
                _ => None,
            })
            .collect();
        for bot_id in &bots {
            guard.remove(bot_id);
        }
        bots
    }
}

/// Formats `(plain_chat_text, xml_prompt_note)` using `crate::prompt` XML tags without literal raw tags.
pub fn build_resume_note(current_url: Option<&str>) -> (String, String) {
    let clean_url = current_url.map(str::trim).filter(|u| !u.is_empty()).map(sanitize_url_for_log);
    let plain = match &clean_url {
        Some(url) => format!(
            "The user finished browser takeover and returned control to you. Current page: {url}. Continue your work."
        ),
        None => "The user finished browser takeover and returned control to you. Continue your work.".to_owned(),
    };
    let element = Element::new(Tag::CodyncNote)
        .attr("kind", "browser_takeover")
        .ours("The user finished browser takeover and returned control to you.");
    let element = match &clean_url {
        Some(url) => element.ours("Current page:").data(url),
        None => element,
    };
    let xml = element.ours("Continue your work.").to_string();
    (plain, xml)
}

/// Persists a host-authored resume note and dispatches `Cmd::Send` so the bot continues after human takeover.
pub fn resume_bot_after_takeover(
    hub: &Arc<Hub>,
    bot_id: &str,
    session_id: &str,
    current_url: Option<&str>,
) -> anyhow::Result<()> {
    let row =
        hub.store.bot(bot_id)?.filter(|r| !r.deleted && !r.config.is_group()).ok_or_else(|| anyhow!("unknown bot"))?;
    let (plain, xml) = build_resume_note(current_url);
    let lane = Lane::main(&row.config.id);
    let entry_id = format!("browser-takeover-{session_id}-{}", uuid::Uuid::new_v4());
    let (entry, added) = hub.add_entry_once(
        &entry_id,
        &lane,
        EntryKind::User,
        0,
        &json!({
            "text": plain,
            (crate::chat::prompt::TOLD): &xml,
            "status": "queued",
            "from": "host",
        }),
    )?;
    if added {
        hub.send_cmd(&row.config.id, Cmd::Send { lane, entry_id: entry.id, text: xml })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::BotStatus;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Store};

    #[test]
    fn lock_state_transitions_and_preemption_guards() {
        let table = BrowserLockTable::default();
        assert_eq!(table.state("bot1"), BrowserLockState::Idle);
        assert_eq!(table.state("bot1").as_wire(), "idle");

        table.acquire_bot("bot1", "turn-1").unwrap();
        assert_eq!(table.state("bot1").as_wire(), "botActive");
        // Another turn cannot steal an active turn's lock.
        assert!(matches!(table.acquire_bot("bot1", "turn-2"), Err(BrowserError::Conflict(_))));
        // Human action is rejected while bot holds the lock.
        assert!(matches!(table.check_human_action_allowed("bot1", "sess-1", "local"), Err(BrowserError::Conflict(_))));

        // Human takeover preempts active bot turn and locks out subsequent bot acquisition.
        let entered = table.enter_takeover("bot1", "sess-1", "dev-a").unwrap();
        assert_eq!(entered.as_wire(), "humanTakeover");
        assert!(matches!(table.acquire_bot("bot1", "turn-1"), Err(BrowserError::Conflict(_))));
        // Releasing bot turn never clears human takeover.
        assert!(!table.release_bot("bot1", None));
        assert_eq!(table.state("bot1").as_wire(), "humanTakeover");

        // Another device cannot act or exit takeover.
        assert!(matches!(table.check_human_action_allowed("bot1", "sess-1", "dev-b"), Err(BrowserError::Forbidden(_))));
        assert!(matches!(table.exit_takeover("bot1", "sess-1", "dev-b"), Err(BrowserError::Forbidden(_))));

        // Owning device can act and release takeover back to Idle.
        assert!(table.check_human_action_allowed("bot1", "sess-1", "dev-a").is_ok());
        assert!(table.exit_takeover("bot1", "sess-1", "dev-a").unwrap());
        assert_eq!(table.state("bot1"), BrowserLockState::Idle);

        // Bot can acquire again after takeover is released.
        table.acquire_bot("bot1", "turn-3").unwrap();
        assert!(table.release_bot("bot1", Some("turn-3")));
        assert_eq!(table.state("bot1"), BrowserLockState::Idle);
    }

    #[tokio::test]
    async fn takeover_resume_injects_codync_note_and_hub_end_turn_releases_bot_lock() {
        let dir = std::env::temp_dir().join(format!("codync-browser-lock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(std::path::Path::new(":memory:")).unwrap();
        let identity = Identity::load_or_create(&dir).unwrap();
        let hub = Hub::new(store, "browser-lock-test".into(), identity, "tok".into(), 0);
        let cfg: BotConfig =
            serde_json::from_value(json!({"id": "b1", "name": "B1", "backend": "claude", "cwd": "/tmp"})).unwrap();
        hub.store.save_bot(&cfg).unwrap();

        let mut rx = hub.attach_bot_for_test("b1");

        // Bot turn lock releases via Hub::end_turn and Hub::set_runtime(NeedsYou).
        hub.browser.acquire_bot_turn("b1", "t1").unwrap();
        assert_eq!(hub.browser.lock_state("b1").as_wire(), "botActive");
        hub.end_turn("b1");
        assert_eq!(hub.browser.lock_state("b1").as_wire(), "idle");

        hub.browser.acquire_bot_turn("b1", "t2").unwrap();
        hub.set_runtime("b1", |r| r.status = BotStatus::Working);
        hub.set_runtime("b1", |r| r.status = BotStatus::NeedsYou);
        assert_eq!(hub.browser.lock_state("b1").as_wire(), "idle");

        // Resume injects sanitized `<codync_note>` over Cmd::Send.
        resume_bot_after_takeover(&hub, "b1", "sess-9", Some("https://user:pw@example.com/app?token=secret#hash"))
            .unwrap();
        let cmd = rx.recv().await.expect("Cmd::Send delivered");
        match cmd {
            Cmd::Send { lane, text, .. } => {
                assert_eq!(lane, Lane::main("b1"));
                assert!(text.contains(Tag::CodyncNote.name()), "must carry CodyncNote tag: {text}");
                assert!(text.contains("browser_takeover"), "must carry browser_takeover kind: {text}");
                assert!(text.contains("https://example.com/app"), "must include sanitized URL: {text}");
                assert!(!text.contains("secret") && !text.contains("token=") && !text.contains("pw"));
            }
            _ => panic!("unexpected command"),
        }

        hub.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn release_takeover_for_device_only_clears_matching_device_takeovers() {
        let table = BrowserLockTable::default();
        table.enter_takeover("b1", "s1", "dev-a").unwrap();
        table.enter_takeover("b2", "s2", "dev-a").unwrap();
        table.enter_takeover("b3", "s3", "dev-b").unwrap();
        table.acquire_bot("b4", "turn-1").unwrap();

        assert_eq!(table.takeover_device_keys(), vec!["dev-a", "dev-b"]);
        let mut released = table.release_takeover_for_device("dev-a");
        released.sort();
        assert_eq!(released, vec!["b1", "b2"]);
        assert_eq!(table.state("b1"), BrowserLockState::Idle);
        assert_eq!(table.state("b2"), BrowserLockState::Idle);
        assert_eq!(
            table.state("b3"),
            BrowserLockState::HumanTakeover { session_id: "s3".into(), device_key: "dev-b".into() }
        );
        assert_eq!(table.state("b4"), BrowserLockState::BotActive { turn_id: "turn-1".into() });
    }
}
