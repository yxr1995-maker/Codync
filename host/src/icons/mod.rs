//! Custom bot, group, and user icons: host validation, local cache and optional encrypted R2 storage.
mod cleanup;
pub(crate) mod image;
pub(crate) use cleanup::run as cleanup_loop;
mod source;
mod storage;
#[cfg(test)]
mod tests;

use crate::{hub::Hub, store::Store};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use tokio::sync::Semaphore;

const KEY: &str = "custom_icons_v1";
const SLOTS: u8 = 128;
pub(crate) const USER_TARGET: &str = "user";
const MAX_CONCURRENT_DECODES: usize = 1;
static DECODE_SEMAPHORE: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONCURRENT_DECODES)));

async fn run_decode_bounded<T, F>(f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let permit = Arc::clone(&DECODE_SEMAPHORE).acquire_owned().await.context("Icon decoder is unavailable")?;
    tokio::task::spawn_blocking(move || {
        let result = f();
        drop(permit);
        result
    })
    .await?
}

async fn decode_raster_bounded(bytes: Vec<u8>, expected_mime: Option<String>) -> Result<Vec<u8>> {
    run_decode_bounded(move || match expected_mime.as_deref() {
        Some(mime) => image::normalize_raster_with_expected_mime(&bytes, Some(mime)),
        None => image::normalize_raster(&bytes),
    })
    .await
}

pub(crate) enum AvatarChange {
    Set { png: Vec<u8> },
    Remove,
}

enum IconWrite {
    Remove,
    Tint(bool),
    Image { png: Vec<u8>, tinted: bool },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Icon {
    slot: u8,
    /// A normalized, metadata-free PNG. Sent only over existing authenticated channels.
    pub data_url: String,
    pub tinted: bool,
}

impl Icon {
    /// The PNG its data URL holds.
    pub fn png(&self) -> Option<Vec<u8>> {
        STANDARD.decode(self.data_url.strip_prefix("data:image/png;base64,")?).ok()
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    pub icons: BTreeMap<String, Icon>,
    pub icons_revision: i64,
}

pub(crate) fn snapshot(store: &Store) -> Result<Snapshot> {
    store.kv_read(KEY)?.map_or_else(|| Ok(Snapshot::default()), |v| Ok(serde_json::from_str(&v)?))
}

pub(crate) fn list(store: &Store) -> Result<BTreeMap<String, Icon>> {
    Ok(snapshot(store)?.icons)
}

pub(crate) fn png_data_url(png: &[u8]) -> String {
    format!("data:image/png;base64,{}", STANDARD.encode(png))
}

pub(crate) fn get_data_url(store: &Store, target: &str) -> Result<Option<String>> {
    Ok(list(store)?.get(target).map(|i| i.data_url.clone()))
}

fn commit(hub: &Hub, icons: BTreeMap<String, Icon>) -> Result<Snapshot> {
    let mut snapshot = Snapshot { icons, icons_revision: 0 };
    hub.store.kv_set_stamped(KEY, |revision| {
        snapshot.icons_revision = revision;
        Ok(serde_json::to_string(&snapshot)?)
    })?;
    let _ =
        hub.events.send(json!({"type": "icons", "icons": snapshot.icons, "iconsRevision": snapshot.icons_revision}));
    Ok(snapshot)
}

fn should_sync_cloud(hub: &Hub) -> bool {
    if crate::remote::cloud::codync_url(hub).is_err() {
        return false;
    }
    crate::remote::owner::owner(&hub.store).is_some() || std::env::var_os("CODYNC_CLOUD_URL").is_some() || cfg!(test)
}

/// Validates and normalizes `avatarImage` input (`data:image/png|jpeg|webp;base64,...`, raw base64 raster bytes,
/// empty string to clear, or `null` to clear when `allow_null_clear` is true). Strictly rejects SVG and HTML.
pub(crate) async fn parse_avatar_image(raw: &Value, allow_null_clear: bool) -> Result<Option<AvatarChange>> {
    let text = match raw {
        Value::Null => return Ok(allow_null_clear.then_some(AvatarChange::Remove)),
        Value::String(s) => s.trim(),
        _ => bail!("avatarImage must be text"),
    };
    if text.is_empty() {
        return Ok(Some(AvatarChange::Remove));
    }
    let (expected_mime, payload) = if text.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:")) {
        let Some((header, data)) = text[5..].split_once(',') else {
            bail!("avatarImage must be a base64 data URL (e.g. data:image/png;base64,...) or base64 image");
        };
        let mut parts = header.split(';');
        let mime = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
        if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/jpg" | "image/webp") {
            bail!("avatarImage must be a PNG, JPEG or WebP image");
        }
        if !parts.any(|p| p.trim().eq_ignore_ascii_case("base64")) {
            bail!("avatarImage data URL must be base64-encoded");
        }
        (Some(mime), data.trim())
    } else {
        (None, text)
    };
    ensure!(!payload.is_empty(), "avatarImage cannot be empty base64 data");
    ensure!(payload.len() <= image::MAX_INPUT.div_ceil(3) * 4, "Choose an image up to 5 MiB");
    let bytes = STANDARD.decode(payload).context("avatarImage has invalid base64 encoding")?;
    let png = decode_raster_bounded(bytes, expected_mime).await?;
    Ok(Some(AvatarChange::Set { png }))
}

async fn write_icon_locked(hub: &Arc<Hub>, target: &str, write: IconWrite) -> Result<Snapshot> {
    let mut icons = list(&hub.store)?;
    match write {
        IconWrite::Remove => {
            if let Some(old) = icons.get(target) {
                if should_sync_cloud(hub) {
                    storage::delete(hub, old.slot).await?;
                }
                icons.remove(target);
            }
        }
        IconWrite::Tint(tinted) => {
            let icon = icons.get_mut(target).context("Choose an image first")?;
            icon.tinted = tinted;
        }
        IconWrite::Image { png, tinted } => {
            // Two slots per update are unnecessary: a failed local commit leaves the old local
            // cache intact, and retrying the same target replaces the same bounded remote slot.
            let slot = icons
                .get(target)
                .map(|i| i.slot)
                .or_else(|| (0..SLOTS).find(|slot| !icons.values().any(|i| i.slot == *slot)))
                .context("This computer has 128 custom icons; remove one before adding another")?;
            if should_sync_cloud(hub) {
                storage::put(hub, slot, &png).await?;
            }
            icons.insert(target.to_owned(), Icon { slot, data_url: png_data_url(&png), tinted });
        }
    }
    commit(hub, icons)
}

pub(crate) async fn apply_avatar_change(hub: &Arc<Hub>, target: &str, change: AvatarChange) -> Result<Snapshot> {
    validate_target(&hub.store, target)?;
    let _guard = hub.store.icon_lock.try_lock().context("Another icon is being saved; try again shortly")?;
    let write = match change {
        AvatarChange::Set { png } => IconWrite::Image { png, tinted: false },
        AvatarChange::Remove => IconWrite::Remove,
    };
    write_icon_locked(hub, target, write).await
}

pub(crate) fn user_avatar(store: &Store) -> Result<Value> {
    let snap = snapshot(store)?;
    Ok(json!({
        "avatarImage": snap.icons.get(USER_TARGET).map(|i| i.data_url.clone()),
        "iconsRevision": snap.icons_revision,
    }))
}

pub(crate) async fn set_user_avatar(hub: &Arc<Hub>, b: &Value) -> Result<Value> {
    let _guard = hub.store.icon_lock.try_lock().context("Another icon is being saved; try again shortly")?;
    let change = if b["remove"] == true {
        ensure!(
            b["data"].is_null() && b["url"].is_null() && b["avatarImage"].is_null(),
            "Choose either remove or a new avatar image"
        );
        AvatarChange::Remove
    } else if b.as_object().is_some_and(|o| o.contains_key("avatarImage")) {
        ensure!(b["data"].is_null() && b["url"].is_null(), "Choose a single image source");
        parse_avatar_image(&b["avatarImage"], true).await?.unwrap_or(AvatarChange::Remove)
    } else if !b["data"].is_null() || !b["url"].is_null() {
        ensure!(b["data"].is_null() || b["url"].is_null(), "Choose a file or an image URL, not both");
        if let Some(url) = b["url"].as_str() {
            let bytes = source::download(url).await?;
            let png = decode_raster_bounded(bytes, None).await?;
            AvatarChange::Set { png }
        } else {
            let data = b["data"].as_str().context("Image data is required")?;
            ensure!(!data.trim().is_empty(), "Image data is required");
            parse_avatar_image(&Value::String(data.to_owned()), false).await?.context("Image data is required")?
        }
    } else {
        bail!("Avatar image or remove flag is required");
    };
    let write = match change {
        AvatarChange::Set { png } => IconWrite::Image { png, tinted: false },
        AvatarChange::Remove => IconWrite::Remove,
    };
    let snap = write_icon_locked(hub, USER_TARGET, write).await?;
    Ok(json!({
        "avatarImage": snap.icons.get(USER_TARGET).map(|i| i.data_url.clone()),
        "icons": snap.icons,
        "iconsRevision": snap.icons_revision,
    }))
}

pub(crate) async fn set(hub: &Arc<Hub>, b: &Value) -> Result<Value> {
    let target = b["target"].as_str().context("Icon target is required")?;
    validate_target(&hub.store, target)?;
    // Bound concurrent decoding and serialize R2 replacements with local commits.
    let _guard = hub.store.icon_lock.try_lock().context("Another icon is being saved; try again shortly")?;
    let write = if b["remove"] == true {
        IconWrite::Remove
    } else if b["data"].is_null() && b["url"].is_null() {
        IconWrite::Tint(b["tinted"].as_bool().context("Icon color mode is required")?)
    } else {
        ensure!(b["data"].is_null() || b["url"].is_null(), "Choose a file or an image URL, not both");
        let bytes = if let Some(url) = b["url"].as_str() {
            source::download(url).await?
        } else {
            let data = b["data"].as_str().context("Image data is required")?;
            ensure!(data.len() <= image::MAX_INPUT.div_ceil(3) * 4, "Choose an image up to 5 MiB");
            STANDARD.decode(data).context("Invalid image encoding")?
        };
        let png = decode_raster_bounded(bytes, None).await?;
        IconWrite::Image { png, tinted: b["tinted"].as_bool().unwrap_or(false) }
    };
    Ok(serde_json::to_value(write_icon_locked(hub, target, write).await?)?)
}

fn validate_target(store: &Store, target: &str) -> Result<()> {
    ensure!(
        !target.is_empty() && target.len() <= 256 && !target.contains(['/', '\\', '\0']) && !target.contains(".."),
        "Invalid icon target"
    );
    if target == USER_TARGET {
        return Ok(());
    }
    ensure!(target.starts_with("bot:"), "Only bots and the user have custom icons");
    ensure!(live_bot(store, target)?, "Unknown bot");
    Ok(())
}

/// Whether `target` names an existing, undeleted bot: the only icons the host keeps besides the user's.
fn live_bot(store: &Store, target: &str) -> Result<bool> {
    let Some(id) = target.strip_prefix("bot:") else { return Ok(false) };
    Ok(store.bot(id)?.is_some_and(|b| !b.deleted))
}
