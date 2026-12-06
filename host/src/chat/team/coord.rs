//! Dedicated per-bot coordination track (`thread-coord-<bot>`).
//!
//! Routes incoming [`BotReply`] outcomes off the bot's user conversation (`Lane::main`) onto a persistent
//! coordination actor so user messages never queue behind multi-bot handoffs, while preserving `reply_hops`,
//! network [`codync_network::Access`] ceilings, and persistent coordination session context.

use super::BotReply;
use crate::LockExt;
use crate::agent::bot::Cmd;
use crate::chat::work::as_thread;
use crate::hub::Hub;
use crate::store::{BotConfig, coord_id, is_thread_id, now_ms};
use anyhow::{Result, anyhow, bail};
use codync_network::Access;
use std::time::Duration;

/// Environment switch to disable the dedicated coordination track (`off` / `0` / `false` / `no`).
pub const ENV_VAR: &str = "CODYNC_COORD_TRACK";

/// Environment override (milliseconds) for the coordination coalescing window.
pub const COALESCE_ENV_VAR: &str = "CODYNC_COORD_COALESCE_MS";

/// Default coalescing window for dense same-`Access` `BotReply` bursts on the coordination track.
pub const DEFAULT_COALESCE_WINDOW: Duration = Duration::from_millis(1500);

/// Whether `raw` (`CODYNC_COORD_TRACK`) enables the coordination track; default is `true`.
pub fn enabled_from(raw: Option<&str>) -> bool {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    !matches!(val.to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no")
}

/// Whether the coordination track is enabled in this process (`CODYNC_COORD_TRACK`, default on).
pub fn enabled() -> bool {
    enabled_from(std::env::var(ENV_VAR).ok().as_deref())
}

/// Whether the coordination track is enabled for `hub` (honors test overrides without mutating global env).
pub fn enabled_for(
    #[cfg_attr(not(test), expect(unused_variables, reason = "test overrides live on Hub only under cfg(test)"))]
    hub: &Hub,
) -> bool {
    #[cfg(test)]
    if let Some(flag) = *hub.coord_track_override.locked() {
        return flag;
    }
    enabled()
}

/// Coalescing window for `BotReply` bursts on `hub`'s coordination tracks.
pub fn coalesce_window(
    #[cfg_attr(not(test), expect(unused_variables, reason = "test overrides live on Hub only under cfg(test)"))]
    hub: &Hub,
) -> Duration {
    #[cfg(test)]
    if let Some(window) = *hub.coord_coalesce_override.locked() {
        return window;
    }
    std::env::var(COALESCE_ENV_VAR)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map_or(DEFAULT_COALESCE_WINDOW, Duration::from_millis)
}

/// Coordination thread id for `bot`.
pub fn id(bot: &str) -> String {
    coord_id(bot)
}

fn build_cfg(owner: &BotConfig, created_at: i64) -> BotConfig {
    let mut cfg = as_thread(owner, owner.clone(), id(&owner.id), created_at);
    // Coordination track never needs desktop automation (`computer`) or bot management (`manage`).
    cfg.computer = false;
    cfg.manage_team = false;
    cfg
}

/// Ensures `owner`'s coordination thread row matches `owner` and its actor is running.
pub fn sync(hub: &Hub, owner: &BotConfig) -> Result<String> {
    if owner.is_thread() || owner.is_group() {
        bail!("coordination thread belongs to a bot, not {}", owner.id);
    }
    let cid = id(&owner.id);
    let row = hub.store.bot(&cid)?;
    if row.as_ref().is_some_and(|r| r.deleted) {
        hub.store.purge_bot(&cid)?;
    }
    let saved = row.filter(|r| !r.deleted).map(|r| r.config);
    let cfg = build_cfg(owner, saved.as_ref().map_or_else(now_ms, |s| s.created_at));
    let changed = saved.as_ref().is_none_or(|s| serde_json::to_value(s).ok() != serde_json::to_value(&cfg).ok());
    if changed {
        {
            let _g = hub.emit_lock.locked();
            hub.store.save_bot(&cfg)?;
        }
        if hub.has_actor(&cid) {
            hub.send_cmd(&cid, Cmd::Reconfigure(Box::new(cfg.clone())))?;
        }
    }
    if !hub.has_actor(&cid) {
        let arc_hub = hub.me().ok_or_else(|| anyhow!("hub is shutting down"))?;
        arc_hub.spawn_bot(cfg);
    }
    Ok(cid)
}

/// Propagates `owner`'s config changes to its coordination thread when one exists.
pub fn follow(hub: &Hub, owner: &BotConfig) {
    if owner.is_thread() || owner.is_group() {
        return;
    }
    let cid = id(&owner.id);
    let Ok(Some(row)) = hub.store.bot(&cid) else { return };
    if row.deleted {
        return;
    }
    let cfg = build_cfg(owner, row.config.created_at);
    let changed = serde_json::to_value(&row.config).ok() != serde_json::to_value(&cfg).ok();
    if !changed {
        return;
    }
    let saved = {
        let _g = hub.emit_lock.locked();
        hub.store.save_bot(&cfg).map(|_| ())
    };
    if let Err(error) = saved
        .and_then(|()| if hub.has_actor(&cid) { hub.send_cmd(&cid, Cmd::Reconfigure(Box::new(cfg))) } else { Ok(()) })
    {
        tracing::warn!(coord = %cid, error = format!("{error:#}"), "couldn't update coordination thread config");
    }
}

/// Tears down `owner_id`'s coordination actor and deletes its stored coordination thread row.
pub fn forget(hub: &Hub, owner_id: &str) {
    if is_thread_id(owner_id) {
        return;
    }
    let cid = id(owner_id);
    hub.end_turn(&cid);
    hub.ceilings.set(&cid, Access::Allow);
    hub.stop_actor(&cid);
    hub.forget_runtime(&cid);
    if hub.store.bot(&cid).ok().flatten().is_some()
        && let Err(error) = hub.store.delete_bot(&cid)
    {
        tracing::warn!(coord = %cid, error = format!("{error:#}"), "couldn't delete coordination thread row");
    }
    let folders =
        [crate::chat::files::root(&cid), crate::chat::artifacts::root(&cid), crate::chat::uploads::data_root(&cid)];
    tokio::task::spawn_blocking(move || {
        for folder in folders {
            if let Err(error) = std::fs::remove_dir_all(&folder)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(error = %error, "couldn't remove coordination thread folders");
            }
        }
    });
}

/// Routes a `BotReply` to `sender`'s coordination track (or back to `sender` when `CODYNC_COORD_TRACK=off`).
pub fn offer_reply(hub: &Hub, sender: &str, reply: BotReply) -> std::result::Result<(), Box<Cmd>> {
    offer_reply_with(hub, sender, reply, enabled_for(hub))
}

/// Best-effort variant of [`offer_reply`].
pub fn send_reply(hub: &Hub, sender: &str, reply: BotReply) -> Result<()> {
    offer_reply(hub, sender, reply).map_err(|_| anyhow!("bot stopped or deleted"))
}

pub(crate) fn offer_reply_with(
    hub: &Hub,
    sender: &str,
    reply: BotReply,
    coord_enabled: bool,
) -> std::result::Result<(), Box<Cmd>> {
    if !coord_enabled {
        tracing::info!(
            bot = sender,
            target = sender,
            hops = reply.hops,
            access = ?reply.access,
            coord = false,
            "routing BotReply to main track"
        );
        return hub.offer_cmd(sender, Cmd::BotReply(reply));
    }
    let cid = id(sender);
    #[cfg(test)]
    if !hub.has_actor(&cid) && hub.is_test_stub_actor(sender) {
        return hub.offer_cmd(sender, Cmd::BotReply(reply));
    }
    if !hub.has_actor(&cid) && !hub.has_actor(sender) {
        return Err(Box::new(Cmd::BotReply(reply)));
    }
    let owner = hub
        .store
        .bot(sender)
        .ok()
        .flatten()
        .filter(|row| !row.deleted && !row.config.is_thread() && !row.config.is_group())
        .map(|row| row.config);
    let Some(owner) = owner else {
        return Err(Box::new(Cmd::BotReply(reply)));
    };
    if let Err(error) = sync(hub, &owner) {
        tracing::warn!(bot = sender, coord = %cid, error = format!("{error:#}"), "couldn't start coordination track");
        return Err(Box::new(Cmd::BotReply(reply)));
    }
    if !hub.has_actor(&cid) {
        return Err(Box::new(Cmd::BotReply(reply)));
    }
    tracing::info!(
        bot = sender,
        target = %cid,
        hops = reply.hops,
        access = ?reply.access,
        coord = true,
        "routing BotReply to coordination track"
    );
    hub.offer_cmd(&cid, Cmd::BotReply(reply))
}
