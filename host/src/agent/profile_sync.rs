//! Cross-machine Login Profile synchronization with strict type separation:
//!
//! - **API Key (`Kind::ApiKey`)**: environment-variable profiles sync automatically/on-demand across paired
//!   online nodes over Codync Network's iroh E2E-encrypted QUIC transport (`Request::ProfileSync`), converging
//!   via `(version, updated_at_ms, origin_computer_id)` and tombstones for deletions.
//! - **OAuth / Account (`Kind::Account`)**: hardcoded forbidden from entering automatic bidirectional sync.
//!   Instead supports explicit **One-Shot Secure Push** (`push_oauth`) to a single online peer slot with
//!   portability verification (rejecting OS Keychain-bound slots with actionable remediation), symlink/traversal
//!   guards, atomic `0700`/`0600` landing, and **Exclusive Ownership** (`Delegated` vs `LocalActive`) so both
//!   computers never refresh the same OAuth refresh token at the same time.

use crate::LockExt;
use crate::agent::login_profiles::{self, Kind, Profile};
use crate::hub::Hub;
use crate::network::Slot;
use crate::store::{Store, now_ms};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use codync_agent::accounts::Account;
use codync_network::ProfileSyncRequest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KV_SYNC_STATE: &str = "login-profile-sync";
const PROTOCOL_VERSION: u32 = 1;
const RPC_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ENV_VALUE_BYTES: usize = 32 * 1024;
const MAX_ENV_PROFILES: usize = 256;
const MAX_OAUTH_FILES: usize = 16;
const MAX_OAUTH_FILE_BYTES: usize = 256 * 1024;
const MAX_OAUTH_BUNDLE_BYTES: usize = 512 * 1024;
const MAX_REL_PATH_LEN: usize = 256;
const MAX_ID_LEN: usize = 64;

/// Guards read-modify-write of `KV_SYNC_STATE` in SQLite `kv`.
///
/// Lock-ordering invariant: never hold `SYNC_LOCK` across `.await` and never hold `SYNC_LOCK` while calling
/// `login_profiles::change` (which locks `login_profiles::CHANGING`).
static SYNC_LOCK: Mutex<()> = Mutex::new(());

/// Per-hub coordinator for cross-machine login profile sync.
#[derive(Default)]
pub struct Coordinator {
    env_sync_lock: tokio::sync::Mutex<()>,
    synced_clocks: Mutex<HashMap<String, u64>>,
    oauth_in_flight: Arc<Mutex<BTreeSet<(String, String)>>>,
    slots_override: Mutex<Option<PathBuf>>,
}

/// Releases an in-flight OAuth slot reservation when the async operation finishes or aborts.
struct OAuthSlotGuard {
    in_flight: Arc<Mutex<BTreeSet<(String, String)>>>,
    key: (String, String),
}

impl Drop for OAuthSlotGuard {
    fn drop(&mut self) {
        self.in_flight.locked().remove(&self.key);
    }
}

impl Coordinator {
    /// Overrides where OAuth account slots live during unit tests so multiple in-process `Hub`s never collide
    /// on the shared `service::data_dir()` path.
    #[cfg(test)]
    pub(crate) fn set_slots_dir_for_test(&self, path: PathBuf) {
        *self.slots_override.locked() = Some(path);
    }

    pub(crate) fn slots_dir(&self) -> PathBuf {
        if let Some(dir) = self.slots_override.locked().clone() {
            return dir;
        }
        login_profiles::slots_dir()
    }

    fn try_acquire_oauth_slot(&self, agent: &str, slot_id: &str) -> Result<OAuthSlotGuard> {
        let key = (codync_agent::backends::agent_id(agent).to_owned(), slot_id.to_owned());
        let mut active = self.oauth_in_flight.locked();
        if !active.insert(key.clone()) {
            return Err(ProfileSyncError::conflict(
                "slot_in_use",
                format!("an OAuth push or ownership change is already in progress for slot '{slot_id}'"),
            ));
        }
        Ok(OAuthSlotGuard { in_flight: Arc::clone(&self.oauth_in_flight), key })
    }

    pub(crate) fn is_oauth_slot_in_flight(&self, agent: &str, slot_id: &str) -> bool {
        let key = (codync_agent::backends::agent_id(agent).to_owned(), slot_id.to_owned());
        self.oauth_in_flight.locked().contains(&key)
    }

    fn mark_peer_synced(&self, peer_endpoint_id: &str, clock: u64) {
        let mut clocks = self.synced_clocks.locked();
        let entry = clocks.entry(peer_endpoint_id.to_owned()).or_insert(0);
        if clock > *entry {
            *entry = clock;
        }
    }

    fn peer_needs_sync(&self, peer_endpoint_id: &str, current_clock: u64) -> bool {
        current_clock > 0 && self.synced_clocks.locked().get(peer_endpoint_id).copied().unwrap_or(0) < current_clock
    }
}

/// Typed error carrying a stable machine-readable code and optional HTTP conflict mapping.
#[derive(Debug, Clone)]
pub struct ProfileSyncError {
    pub code: &'static str,
    pub message: String,
    pub conflict: bool,
}

impl ProfileSyncError {
    fn bad(code: &'static str, message: impl Into<String>) -> anyhow::Error {
        Self { code, message: message.into(), conflict: false }.into()
    }

    fn conflict(code: &'static str, message: impl Into<String>) -> anyhow::Error {
        Self { code, message: message.into(), conflict: true }.into()
    }

    fn oauth_auto_sync_forbidden() -> anyhow::Error {
        Self::bad(
            "oauth_auto_sync_forbidden",
            "OAuth/account login profiles cannot enter automatic bidirectional sync; use one-shot OAuth push instead",
        )
    }
}

impl fmt::Display for ProfileSyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for ProfileSyncError {}

/// Ownership state of an OAuth (`Kind::Account`) profile on this computer.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum OwnershipState {
    /// Active locally on this machine (never pushed away, or explicitly reclaimed).
    #[default]
    LocalActive,
    /// One-shot pushed to a remote node; blocked from local bots, fallbacks, and CLI checks to prevent
    /// dual refresh-token kicking.
    Delegated,
    /// Received from a remote node via one-shot push and currently active on this machine.
    RemoteReceived,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OAuthOwnership {
    #[serde(default)]
    pub state: OwnershipState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_computer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_computer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_slot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_computer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_computer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reclaimed_at_ms: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct EnvSyncMeta {
    profile_id: String,
    agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default)]
    number: u32,
    #[serde(default)]
    vars: Vec<String>,
    /// Domain-separated SHA-256 hex digest of sorted `(name, value)` pairs; never stores plaintext secrets.
    #[serde(default)]
    content_sha256: String,
    version: u64,
    updated_at_ms: i64,
    origin_computer_id: String,
    #[serde(default)]
    deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deleted_at_ms: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct PeerSyncSummary {
    synced_at_ms: i64,
    applied: usize,
    deleted: usize,
    skipped: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn default_auto_sync_env() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SyncState {
    #[serde(default = "default_auto_sync_env")]
    auto_sync_env: bool,
    #[serde(default)]
    version_clock: u64,
    #[serde(default)]
    env_records: BTreeMap<String, EnvSyncMeta>,
    #[serde(default)]
    oauth_ownership: BTreeMap<String, OAuthOwnership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_env_sync_ms: Option<i64>,
    #[serde(default)]
    last_env_sync_peers: BTreeMap<String, PeerSyncSummary>,
}

impl Default for SyncState {
    fn default() -> Self {
        Self {
            auto_sync_env: default_auto_sync_env(),
            version_clock: 0,
            env_records: BTreeMap::new(),
            oauth_ownership: BTreeMap::new(),
            last_env_sync_ms: None,
            last_env_sync_peers: BTreeMap::new(),
        }
    }
}

fn load_state(store: &Store) -> SyncState {
    store.kv_get(KV_SYNC_STATE).and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

fn read_state(store: &Store) -> SyncState {
    let _guard = SYNC_LOCK.locked();
    load_state(store)
}

fn mutate_state<T>(store: &Store, apply: impl FnOnce(&mut SyncState) -> Result<T>) -> Result<T> {
    let _guard = SYNC_LOCK.locked();
    let mut state = load_state(store);
    let out = apply(&mut state)?;
    store.kv_set(KV_SYNC_STATE, &serde_json::to_string(&state)?)?;
    Ok(out)
}

// MARK: Exclusive Ownership Guard hooks

/// Returns `true` when `profile_id` is currently delegated to another computer.
pub(crate) fn is_delegated(store: &Store, profile_id: &str) -> bool {
    read_state(store).oauth_ownership.get(profile_id).is_some_and(|owner| owner.state == OwnershipState::Delegated)
}

/// Returns the assigned remote target name when `profile_id` is currently delegated.
pub(crate) fn delegated_target(store: &Store, profile_id: &str) -> Option<String> {
    let state = read_state(store);
    let owner = state.oauth_ownership.get(profile_id)?;
    (owner.state == OwnershipState::Delegated)
        .then(|| owner.assigned_computer.clone().unwrap_or_else(|| "remote".to_owned()))
}

/// Conflict error returned when deleting an OAuth slot that is currently delegated to another machine.
pub(crate) fn delegated_remove_error(profile_id: &str, assigned: &str) -> anyhow::Error {
    ProfileSyncError::conflict(
        "already_delegated",
        format!(
            "OAuth login profile '{profile_id}' is currently delegated to '{assigned}'; reclaim ownership before removing it so the active remote session is not revoked"
        ),
    )
}

/// Conflict error returned when deleting an OAuth slot while a push or ownership change is active.
pub(crate) fn slot_in_use_error(profile_id: &str) -> anyhow::Error {
    ProfileSyncError::conflict(
        "slot_in_use",
        format!(
            "OAuth login profile '{profile_id}' has a sync or ownership operation in progress; wait until it finishes"
        ),
    )
}

/// Blocks local execution (`env`, `prepare`, `hold`) when an OAuth profile is delegated to a remote node.
pub(crate) fn ensure_local_usable(store: &Store, profile: &Profile) -> Result<()> {
    if profile.kind != Kind::Account {
        return Ok(());
    }
    if let Some(target) = delegated_target(store, &profile.account.id) {
        return Err(ProfileSyncError::conflict(
            "already_delegated",
            format!(
                "OAuth login profile '{}' is delegated to '{target}' and disabled locally to prevent token conflicts; reclaim ownership first to use it here",
                profile.called()
            ),
        ));
    }
    Ok(())
}

// MARK: Wire protocol (all secret-bearing fields redacted in Debug)

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct EnvSyncItem {
    kind: Kind,
    profile_id: String,
    agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default)]
    number: u32,
    version: u64,
    updated_at_ms: i64,
    origin_computer_id: String,
    #[serde(default)]
    deleted: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    vars: BTreeMap<String, String>,
}

impl fmt::Debug for EnvSyncItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let var_names: Vec<&str> = self.vars.keys().map(String::as_str).collect();
        f.debug_struct("EnvSyncItem")
            .field("kind", &self.kind)
            .field("profile_id", &self.profile_id)
            .field("agent", &self.agent)
            .field("label", &self.label)
            .field("number", &self.number)
            .field("version", &self.version)
            .field("updated_at_ms", &self.updated_at_ms)
            .field("origin_computer_id", &self.origin_computer_id)
            .field("deleted", &self.deleted)
            .field("vars", &var_names)
            .finish()
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct OAuthBundleFile {
    rel_path: String,
    content_b64: String,
    sha256: String,
}

impl fmt::Debug for OAuthBundleFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthBundleFile")
            .field("rel_path", &self.rel_path)
            .field("sha256", &self.sha256)
            .field("b64_len", &self.content_b64.len())
            .finish()
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(tag = "op", rename_all = "camelCase")]
enum WireRequest {
    #[serde(rename_all = "camelCase")]
    EnvSync { protocol_version: u32, sender_computer_id: String, sender_version_clock: u64, items: Vec<EnvSyncItem> },
    #[serde(rename_all = "camelCase")]
    OAuthPush {
        protocol_version: u32,
        sender_computer_id: String,
        source_profile_id: String,
        target_slot_id: String,
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        email: Option<String>,
        #[serde(default)]
        overwrite: bool,
        files: Vec<OAuthBundleFile>,
    },
    #[serde(rename_all = "camelCase")]
    OAuthRelease {
        protocol_version: u32,
        sender_computer_id: String,
        slot_id: String,
        #[serde(default = "default_auto_sync_env")]
        clear_credentials: bool,
    },
}

impl fmt::Debug for WireRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EnvSync { protocol_version, sender_computer_id, sender_version_clock, items } => f
                .debug_struct("WireRequest::EnvSync")
                .field("protocol_version", protocol_version)
                .field("sender_computer_id", sender_computer_id)
                .field("sender_version_clock", sender_version_clock)
                .field("items", items)
                .finish(),
            Self::OAuthPush {
                protocol_version,
                sender_computer_id,
                source_profile_id,
                target_slot_id,
                agent,
                overwrite,
                files,
                ..
            } => f
                .debug_struct("WireRequest::OAuthPush")
                .field("protocol_version", protocol_version)
                .field("sender_computer_id", sender_computer_id)
                .field("source_profile_id", source_profile_id)
                .field("target_slot_id", target_slot_id)
                .field("agent", agent)
                .field("overwrite", overwrite)
                .field("files", files)
                .finish(),
            Self::OAuthRelease { protocol_version, sender_computer_id, slot_id, clear_credentials } => f
                .debug_struct("WireRequest::OAuthRelease")
                .field("protocol_version", protocol_version)
                .field("sender_computer_id", sender_computer_id)
                .field("slot_id", slot_id)
                .field("clear_credentials", clear_credentials)
                .finish(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(tag = "op")]
enum WireResponse {
    #[serde(rename = "envSyncAck", rename_all = "camelCase")]
    EnvSync {
        receiver_computer_id: String,
        receiver_version_clock: u64,
        applied: usize,
        deleted: usize,
        skipped: usize,
        items: Vec<EnvSyncItem>,
    },
    #[serde(rename = "oAuthPushAck", rename_all = "camelCase")]
    OAuthPush {
        receiver_computer_id: String,
        target_slot_id: String,
        files_written: usize,
        bytes_written: usize,
        signed_in: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        email: Option<String>,
    },
    #[serde(rename = "oAuthReleaseAck", rename_all = "camelCase")]
    OAuthRelease { receiver_computer_id: String, slot_id: String, paused: bool, credentials_cleared: bool },
}

impl fmt::Debug for WireResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EnvSync { receiver_computer_id, receiver_version_clock, applied, deleted, skipped, items } => f
                .debug_struct("WireResponse::EnvSync")
                .field("receiver_computer_id", receiver_computer_id)
                .field("receiver_version_clock", receiver_version_clock)
                .field("applied", applied)
                .field("deleted", deleted)
                .field("skipped", skipped)
                .field("items", items)
                .finish(),
            Self::OAuthPush {
                receiver_computer_id, target_slot_id, files_written, bytes_written, signed_in, ..
            } => f
                .debug_struct("WireResponse::OAuthPush")
                .field("receiver_computer_id", receiver_computer_id)
                .field("target_slot_id", target_slot_id)
                .field("files_written", files_written)
                .field("bytes_written", bytes_written)
                .field("signed_in", signed_in)
                .finish(),
            Self::OAuthRelease { receiver_computer_id, slot_id, paused, credentials_cleared } => f
                .debug_struct("WireResponse::OAuthRelease")
                .field("receiver_computer_id", receiver_computer_id)
                .field("slot_id", slot_id)
                .field("paused", paused)
                .field("credentials_cleared", credentials_cleared)
                .finish(),
        }
    }
}

// MARK: Validation & digest helpers

fn validate_env_profile_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return Err(ProfileSyncError::bad("invalid_profile_id", format!("invalid login profile id '{id}'")));
    }
    Ok(())
}

fn validate_oauth_slot_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id.chars().next().is_some_and(|c| c.is_ascii_hexdigit())
        && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if !valid {
        return Err(ProfileSyncError::bad(
            "invalid_profile_id",
            format!("invalid OAuth slot id '{id}': expected 1-{MAX_ID_LEN} hex/hyphen characters"),
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    digest.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn env_content_sha256(vars: &BTreeMap<String, String>) -> String {
    use std::fmt::Write as _;

    let mut h = Sha256::new();
    h.update(b"codync-env-profile-v1\0");
    for (k, v) in vars {
        h.update((k.len() as u64).to_le_bytes());
        h.update(k.as_bytes());
        h.update((v.len() as u64).to_le_bytes());
        h.update(v.as_bytes());
    }
    h.finalize().iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn compare_env_order(a_ver: u64, a_ts: i64, a_cid: &str, b_ver: u64, b_ts: i64, b_cid: &str) -> Ordering {
    a_ver.cmp(&b_ver).then_with(|| a_ts.cmp(&b_ts)).then_with(|| a_cid.cmp(b_cid))
}

// MARK: Local mutation & network hooks

/// Records local metadata changes for an API key profile and fires background auto-sync if enabled.
/// Strictly ignores `Kind::Account` profiles.
pub fn on_local_profile_mutated(hub: &Arc<Hub>, profile_id: &str) {
    let Ok(profile) = login_profiles::find(&hub.store, profile_id) else {
        return;
    };
    if profile.kind != Kind::ApiKey {
        return;
    }
    let cid = hub.identity.computer_id();
    let read_vault = hub.store.secret_key.locked().is_some();
    if let Err(error) = reconcile_local_env_metadata(&hub.store, &cid, read_vault) {
        tracing::debug!(error = format!("{error:#}"), "skipped env profile sync metadata refresh");
        return;
    }
    let hub = hub.clone();
    tokio::spawn(async move {
        maybe_auto_sync_env(hub).await;
    });
}

/// Records deletion tombstone (for `Kind::ApiKey`) or drops ownership metadata (for `Kind::Account`).
pub fn on_profile_removed(hub: &Hub, profile: &Profile) {
    let cid = hub.identity.computer_id();
    let mut removed_env = false;
    let res = mutate_state(&hub.store, |state| {
        if profile.kind == Kind::ApiKey {
            state.version_clock = state.version_clock.saturating_add(1);
            let now = now_ms();
            let version = state.version_clock;
            state.env_records.insert(
                profile.account.id.clone(),
                EnvSyncMeta {
                    profile_id: profile.account.id.clone(),
                    agent: profile.account.agent.clone(),
                    label: profile.account.label.clone(),
                    number: profile.account.number,
                    vars: Vec::new(),
                    content_sha256: String::new(),
                    version,
                    updated_at_ms: now,
                    origin_computer_id: cid.clone(),
                    deleted: true,
                    deleted_at_ms: Some(now),
                },
            );
            removed_env = true;
        } else {
            state.oauth_ownership.remove(&profile.account.id);
        }
        Ok(())
    });
    if let Err(error) = res {
        tracing::warn!(error = format!("{error:#}"), "couldn't update login profile sync state on removal");
        return;
    }
    if removed_env && let Some(hub) = hub.me() {
        tokio::spawn(async move {
            maybe_auto_sync_env(hub).await;
        });
    }
}

/// Triggered when network peer state changes (`watch` loop): pushes pending Env profiles to newly online peers
/// without touching the vault when no `ApiKey` profiles exist.
pub fn on_network_changed(hub: Arc<Hub>) {
    let state = read_state(&hub.store);
    let has_env_profiles =
        !state.env_records.is_empty() || login_profiles::all(&hub.store).into_iter().any(|p| p.kind == Kind::ApiKey);
    if !state.auto_sync_env || !has_env_profiles {
        return;
    }
    let peers_pending = hub
        .network
        .profile_sync_peers()
        .into_iter()
        .any(|(_, p)| p.online && hub.profile_sync.peer_needs_sync(&p.id.to_string(), state.version_clock));
    if !peers_pending {
        return;
    }
    tokio::spawn(async move {
        maybe_auto_sync_env(hub).await;
    });
}

async fn maybe_auto_sync_env(hub: Arc<Hub>) {
    if hub.is_stopping() {
        return;
    }
    let auto_on = read_state(&hub.store).auto_sync_env;
    if !auto_on {
        return;
    }
    if hub.store.secret_key.locked().is_none() && !crate::remote::managed::is_managed(&hub.store) {
        let all = login_profiles::all(&hub.store);
        let any_vault_vars = all.iter().any(|p| p.kind == Kind::ApiKey && !p.vars.is_empty());
        let folder_vault = std::env::var("CODYNC_VAULT").as_deref() == Ok("folder");
        if any_vault_vars && (!folder_vault || crate::market::vault::unlock(hub.clone()).await.is_err()) {
            return;
        }
    }
    let _ = sync_env(&hub, None, None, None).await;
}

// MARK: Status query

/// Returns the sync policy, per-profile ownership / sync state, and peer summaries (strictly secret-free).
pub fn status(hub: &Hub, profile_id: Option<&str>) -> Result<Value> {
    let cid = hub.identity.computer_id();
    let read_vault = hub.store.secret_key.locked().is_some();
    let _ = reconcile_local_env_metadata(&hub.store, &cid, read_vault);
    let state = read_state(&hub.store);
    let profiles = login_profiles::all(&hub.store);
    let peers: Vec<Value> = hub
        .network
        .profile_sync_peers()
        .into_iter()
        .map(|(slot, peer)| {
            let summary = state.last_env_sync_peers.get(&peer.id.to_string());
            json!({
                "computer": peer.name,
                "network": slot.name,
                "endpointId": peer.id.to_string(),
                "online": peer.online,
                "lastSync": summary,
            })
        })
        .collect();

    if let Some(id) = profile_id {
        let profile = login_profiles::find(&hub.store, id)?;
        return Ok(json!({
            "autoSyncEnv": state.auto_sync_env,
            "versionClock": state.version_clock,
            "lastEnvSyncAtMs": state.last_env_sync_ms,
            "profile": profile_status_json(&profile, &state),
            "peers": peers,
        }));
    }

    let items: Vec<Value> = profiles.iter().map(|p| profile_status_json(p, &state)).collect();
    let tombstones: Vec<Value> = state
        .env_records
        .values()
        .filter(|r| r.deleted)
        .map(|r| {
            json!({
                "id": r.profile_id,
                "agent": r.agent,
                "version": r.version,
                "deletedAtMs": r.deleted_at_ms,
            })
        })
        .collect();

    Ok(json!({
        "autoSyncEnv": state.auto_sync_env,
        "versionClock": state.version_clock,
        "lastEnvSyncAtMs": state.last_env_sync_ms,
        "profiles": items,
        "envTombstones": tombstones,
        "peers": peers,
    }))
}

fn profile_status_json(profile: &Profile, state: &SyncState) -> Value {
    let id = &profile.account.id;
    match profile.kind {
        Kind::ApiKey => {
            let meta = state.env_records.get(id);
            json!({
                "id": id,
                "kind": Kind::ApiKey,
                "agent": profile.account.agent,
                "label": profile.account.label,
                "vars": profile.vars,
                "syncMode": "autoE2e",
                "version": meta.map_or(0, |m| m.version),
                "updatedAtMs": meta.map(|m| m.updated_at_ms),
                "contentSha256": meta.map(|m| m.content_sha256.as_str()),
            })
        }
        Kind::Account => {
            let ownership = state.oauth_ownership.get(id).cloned().unwrap_or_default();
            let usable_locally = ownership.state != OwnershipState::Delegated;
            json!({
                "id": id,
                "kind": Kind::Account,
                "agent": profile.account.agent,
                "label": profile.account.label,
                "email": profile.account.email,
                "signedIn": profile.account.signed_in,
                "syncMode": "oneShotOAuthOnly",
                "autoSyncAllowed": false,
                "usableLocally": usable_locally,
                "ownership": ownership,
            })
        }
    }
}

// MARK: Env / API Key E2E Sync

struct EnvSnapshot {
    profile: Profile,
    vars_map: Option<BTreeMap<String, String>>,
    proxied_vars: Vec<String>,
    digest: String,
}

fn reconcile_local_env_metadata(store: &Store, local_cid: &str, read_vault: bool) -> Result<()> {
    let profiles = login_profiles::all(store);
    let mut snapshots: Vec<EnvSnapshot> = Vec::new();
    for profile in profiles {
        if profile.kind != Kind::ApiKey {
            continue;
        }
        if read_vault {
            let visible_vars = login_profiles::keys::export_vars(store, &profile.account.id)?;
            let proxied_vars = login_profiles::keys::proxied_names(store, &profile.account.id)?;
            let digest = if proxied_vars.is_empty() { env_content_sha256(&visible_vars) } else { String::new() };
            snapshots.push(EnvSnapshot { profile, vars_map: Some(visible_vars), proxied_vars, digest });
        } else {
            snapshots.push(EnvSnapshot { profile, vars_map: None, proxied_vars: Vec::new(), digest: String::new() });
        }
    }

    mutate_state(store, |state| {
        let now = now_ms();
        let mut active_ids = BTreeSet::new();
        for snap in &snapshots {
            let id = &snap.profile.account.id;
            active_ids.insert(id.clone());
            let has_proxied = !snap.proxied_vars.is_empty();
            let var_names: Vec<String> = if let Some(m) = &snap.vars_map {
                let mut merged: BTreeSet<String> = m.keys().cloned().collect();
                merged.extend(snap.proxied_vars.iter().cloned());
                merged.into_iter().collect()
            } else {
                snap.profile.vars.clone()
            };
            let effective_digest = if snap.vars_map.is_some() && !has_proxied {
                snap.digest.clone()
            } else {
                state.env_records.get(id).map_or_else(String::new, |prev| prev.content_sha256.clone())
            };
            let changed = match state.env_records.get(id) {
                None => true,
                Some(prev) => {
                    prev.deleted
                        || prev.agent != snap.profile.account.agent
                        || prev.label != snap.profile.account.label
                        || prev.number != snap.profile.account.number
                        || prev.vars != var_names
                        || (snap.vars_map.is_some() && !has_proxied && prev.content_sha256 != effective_digest)
                }
            };
            if changed {
                state.version_clock = state.version_clock.saturating_add(1);
                state.env_records.insert(
                    id.clone(),
                    EnvSyncMeta {
                        profile_id: id.clone(),
                        agent: snap.profile.account.agent.clone(),
                        label: snap.profile.account.label.clone(),
                        number: snap.profile.account.number,
                        vars: var_names,
                        content_sha256: effective_digest,
                        version: state.version_clock,
                        updated_at_ms: now,
                        origin_computer_id: local_cid.to_owned(),
                        deleted: false,
                        deleted_at_ms: None,
                    },
                );
            }
        }
        for (id, meta) in &mut state.env_records {
            if !meta.deleted && !active_ids.contains(id) {
                state.version_clock = state.version_clock.saturating_add(1);
                meta.deleted = true;
                meta.deleted_at_ms = Some(now);
                meta.updated_at_ms = now;
                meta.version = state.version_clock;
                local_cid.clone_into(&mut meta.origin_computer_id);
                meta.vars.clear();
                meta.content_sha256.clear();
            }
        }
        Ok(())
    })
}

fn build_outbound_env_items(
    store: &Store,
    state: &SyncState,
    filter_ids: Option<&[String]>,
) -> Result<Vec<EnvSyncItem>> {
    let profiles: HashMap<String, Profile> = login_profiles::all(store)
        .into_iter()
        .filter(|p| p.kind == Kind::ApiKey)
        .map(|p| (p.account.id.clone(), p))
        .collect();

    let mut items = Vec::new();
    for (id, meta) in &state.env_records {
        if let Some(filter) = filter_ids
            && !filter.iter().any(|wanted| wanted == id)
        {
            continue;
        }
        if meta.deleted {
            items.push(EnvSyncItem {
                kind: Kind::ApiKey,
                profile_id: meta.profile_id.clone(),
                agent: meta.agent.clone(),
                label: meta.label.clone(),
                number: meta.number,
                version: meta.version,
                updated_at_ms: meta.updated_at_ms,
                origin_computer_id: meta.origin_computer_id.clone(),
                deleted: true,
                vars: BTreeMap::new(),
            });
            continue;
        }
        let Some(profile) = profiles.get(id) else {
            continue;
        };
        // Managed cloud computers move proxyable keys into keeper (write-only to host), leaving the
        // visible vault map incomplete or `{}`. Never re-emit such partial/empty items onto peers.
        if !login_profiles::keys::proxied_names(store, id)?.is_empty() {
            continue;
        }
        let vars = login_profiles::keys::export_vars(store, id)?;
        if crate::remote::managed::is_managed(store) && profile.vars.iter().any(|name| !vars.contains_key(name)) {
            continue;
        }
        items.push(EnvSyncItem {
            kind: Kind::ApiKey,
            profile_id: id.clone(),
            agent: profile.account.agent.clone(),
            label: profile.account.label.clone(),
            number: profile.account.number,
            version: meta.version,
            updated_at_ms: meta.updated_at_ms,
            origin_computer_id: meta.origin_computer_id.clone(),
            deleted: false,
            vars,
        });
    }
    Ok(items)
}

fn validate_incoming_env_items(items: &[EnvSyncItem]) -> Result<()> {
    if items.len() > MAX_ENV_PROFILES {
        return Err(ProfileSyncError::bad(
            "payload_too_large",
            format!("env sync exceeds maximum {MAX_ENV_PROFILES} profiles"),
        ));
    }
    for item in items {
        if item.kind != Kind::ApiKey {
            return Err(ProfileSyncError::oauth_auto_sync_forbidden());
        }
        validate_env_profile_id(&item.profile_id)?;
        let valid_agent = !item.agent.is_empty()
            && item.agent.len() <= MAX_ID_LEN
            && item.agent.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid_agent {
            return Err(ProfileSyncError::bad("invalid_path", "invalid agent id in env sync"));
        }
        if item.vars.len() > login_profiles::keys::MAX_SYNC_VARS {
            return Err(ProfileSyncError::bad(
                "payload_too_large",
                format!("env profile '{}' exceeds {} variables", item.profile_id, login_profiles::keys::MAX_SYNC_VARS),
            ));
        }
        for (name, val) in &item.vars {
            if !login_profiles::keys::is_offered(name) {
                return Err(ProfileSyncError::bad(
                    "invalid_path",
                    format!("variable `{name}` cannot be synced in a login profile"),
                ));
            }
            if val.trim().is_empty() || val.len() > MAX_ENV_VALUE_BYTES {
                return Err(ProfileSyncError::bad(
                    "payload_too_large",
                    format!("variable `{name}` value is empty or exceeds {MAX_ENV_VALUE_BYTES} bytes"),
                ));
            }
        }
    }
    Ok(())
}

struct ApplyEnvStats {
    applied: usize,
    deleted: usize,
    skipped: usize,
    max_version_seen: u64,
}

fn apply_incoming_env_items(hub: &Hub, items: &[EnvSyncItem], sender_clock: u64) -> Result<ApplyEnvStats> {
    validate_incoming_env_items(items)?;

    let existing_snapshot = read_state(&hub.store);
    let existing_profiles: HashMap<String, Profile> =
        login_profiles::all(&hub.store).into_iter().map(|p| (p.account.id.clone(), p)).collect();

    let mut applied = 0usize;
    let mut deleted = 0usize;
    let mut skipped = 0usize;
    let mut winners: Vec<(EnvSyncItem, EnvSyncMeta)> = Vec::new();

    for item in items {
        if let Some(existing) = existing_profiles.get(&item.profile_id)
            && existing.kind != Kind::ApiKey
        {
            return Err(ProfileSyncError::bad(
                "kind_mismatch",
                format!("refusing to apply env sync onto local OAuth login profile '{}'", item.profile_id),
            ));
        }
        if let Some(local_meta) = existing_snapshot.env_records.get(&item.profile_id) {
            let cmp = compare_env_order(
                item.version,
                item.updated_at_ms,
                &item.origin_computer_id,
                local_meta.version,
                local_meta.updated_at_ms,
                &local_meta.origin_computer_id,
            );
            if cmp != Ordering::Greater {
                skipped += 1;
                continue;
            }
        }

        if item.deleted {
            login_profiles::keys::forget(&hub.store, &item.profile_id)?;
            login_profiles::change(&hub.store, |profiles| {
                profiles.retain(|p| p.account.id != item.profile_id);
                Ok(())
            })?;
            let meta = EnvSyncMeta {
                profile_id: item.profile_id.clone(),
                agent: item.agent.clone(),
                label: item.label.clone(),
                number: item.number,
                vars: Vec::new(),
                content_sha256: String::new(),
                version: item.version,
                updated_at_ms: item.updated_at_ms,
                origin_computer_id: item.origin_computer_id.clone(),
                deleted: true,
                deleted_at_ms: Some(item.updated_at_ms),
            };
            deleted += 1;
            winners.push((item.clone(), meta));
        } else {
            let var_names: Vec<String> = item.vars.keys().cloned().collect();
            let digest = env_content_sha256(&item.vars);
            login_profiles::keys::replace_vars(&hub.store, &item.profile_id, &item.vars)?;
            let agent_norm = codync_agent::backends::agent_id(&item.agent).to_owned();
            login_profiles::change(&hub.store, |profiles| {
                if let Some(existing) = profiles.iter_mut().find(|p| p.account.id == item.profile_id) {
                    if existing.kind != Kind::ApiKey {
                        return Err(ProfileSyncError::bad(
                            "kind_mismatch",
                            format!("cannot overwrite non-API-key profile '{}'", item.profile_id),
                        ));
                    }
                    existing.account.agent.clone_from(&agent_norm);
                    existing.account.label.clone_from(&item.label);
                    existing.vars.clone_from(&var_names);
                    existing.account.signed_in = !var_names.is_empty();
                } else {
                    let others: Vec<Account> = profiles.iter().map(|p| p.account.clone()).collect();
                    let mut account = Account::new(item.profile_id.clone(), &agent_norm, &others);
                    if item.number > 0 {
                        account.number = item.number;
                    }
                    account.label.clone_from(&item.label);
                    account.signed_in = !var_names.is_empty();
                    profiles.push(Profile { account, kind: Kind::ApiKey, vars: var_names.clone() });
                }
                Ok(())
            })?;
            codync_agent::backends::clear_prompt_refused(&item.profile_id);
            let meta = EnvSyncMeta {
                profile_id: item.profile_id.clone(),
                agent: agent_norm,
                label: item.label.clone(),
                number: item.number,
                vars: var_names,
                content_sha256: digest,
                version: item.version,
                updated_at_ms: item.updated_at_ms,
                origin_computer_id: item.origin_computer_id.clone(),
                deleted: false,
                deleted_at_ms: None,
            };
            applied += 1;
            winners.push((item.clone(), meta));
        }
    }

    let max_version_seen = mutate_state(&hub.store, |state| {
        state.version_clock = state.version_clock.max(sender_clock);
        for (item, meta) in winners {
            let should_write = state.env_records.get(&item.profile_id).is_none_or(|cur| {
                compare_env_order(
                    meta.version,
                    meta.updated_at_ms,
                    &meta.origin_computer_id,
                    cur.version,
                    cur.updated_at_ms,
                    &cur.origin_computer_id,
                ) == Ordering::Greater
            });
            if should_write {
                state.version_clock = state.version_clock.max(meta.version);
                state.env_records.insert(item.profile_id, meta);
            }
        }
        Ok(state.version_clock)
    })?;

    if applied > 0 || deleted > 0 {
        crate::usage::login_profiles_changed(hub);
    }

    Ok(ApplyEnvStats { applied, deleted, skipped, max_version_seen })
}

/// Synchronizes API Key (`Kind::ApiKey`) login profiles over E2E-encrypted Codync Network channels.
/// Rejects any attempt to include an OAuth (`Kind::Account`) profile with `oauth_auto_sync_forbidden`.
pub async fn sync_env(
    hub: &Hub,
    target_computer: Option<&str>,
    filter_profile_ids: Option<&[String]>,
    set_auto_sync: Option<bool>,
) -> Result<Value> {
    let all_profiles = login_profiles::all(&hub.store);
    if let Some(ids) = filter_profile_ids {
        for id in ids {
            validate_env_profile_id(id)?;
            if let Some(found) = all_profiles.iter().find(|p| p.account.id == *id)
                && found.kind != Kind::ApiKey
            {
                return Err(ProfileSyncError::oauth_auto_sync_forbidden());
            }
        }
    }

    if let Some(auto) = set_auto_sync {
        mutate_state(&hub.store, |state| {
            state.auto_sync_env = auto;
            Ok(())
        })?;
    }

    let excluded_oauth_count = all_profiles.iter().filter(|p| p.kind == Kind::Account).count();
    let _sync_guard = hub.profile_sync.env_sync_lock.lock().await;

    let cid = hub.identity.computer_id();
    reconcile_local_env_metadata(&hub.store, &cid, true)?;
    let state_before = read_state(&hub.store);
    let outbound_items = build_outbound_env_items(&hub.store, &state_before, filter_profile_ids)?;

    let targets: Vec<(Slot, codync_network::Peer)> = match target_computer {
        Some(target) => {
            let resolved = hub
                .network
                .resolve_profile_sync_peer(target)
                .map_err(|e| ProfileSyncError::bad("peer_unavailable", format!("{e:#}")))?;
            vec![resolved]
        }
        None => hub.network.profile_sync_peers().into_iter().filter(|(_, p)| p.online).collect(),
    };

    let req = WireRequest::EnvSync {
        protocol_version: PROTOCOL_VERSION,
        sender_computer_id: cid,
        sender_version_clock: state_before.version_clock,
        items: outbound_items.clone(),
    };
    let req_value = serde_json::to_value(&req)?;

    let mut peer_results = Vec::new();
    let mut total_applied = 0usize;
    let mut total_deleted = 0usize;
    let mut total_skipped = 0usize;

    for (slot, peer) in &targets {
        let ep_key = peer.id.to_string();
        match slot.node.profile_sync_call(&peer.name, req_value.clone(), RPC_TIMEOUT).await {
            Ok(raw_resp) => {
                let parsed: WireResponse = serde_json::from_value(raw_resp).map_err(|e| {
                    ProfileSyncError::bad(
                        "remote_rejected",
                        format!("invalid profile sync response from {}: {e}", peer.name),
                    )
                })?;
                let WireResponse::EnvSync {
                    receiver_version_clock,
                    applied: remote_applied,
                    deleted: remote_deleted,
                    skipped: remote_skipped,
                    items: remote_items,
                    ..
                } = parsed
                else {
                    return Err(ProfileSyncError::bad("remote_rejected", "unexpected response type to env sync"));
                };
                let filtered_remote: Vec<EnvSyncItem> = match filter_profile_ids {
                    Some(ids) => {
                        remote_items.into_iter().filter(|it| ids.iter().any(|w| w == &it.profile_id)).collect()
                    }
                    None => remote_items,
                };
                let stats = apply_incoming_env_items(hub, &filtered_remote, receiver_version_clock)?;
                total_applied += stats.applied;
                total_deleted += stats.deleted;
                total_skipped += stats.skipped;
                let now = now_ms();
                let summary = PeerSyncSummary {
                    synced_at_ms: now,
                    applied: stats.applied,
                    deleted: stats.deleted,
                    skipped: stats.skipped,
                    error: None,
                };
                let _ = mutate_state(&hub.store, |state| {
                    state.last_env_sync_ms = Some(now);
                    state.last_env_sync_peers.insert(ep_key.clone(), summary.clone());
                    Ok(())
                });
                hub.profile_sync.mark_peer_synced(&ep_key, stats.max_version_seen);
                peer_results.push(json!({
                    "computer": peer.name,
                    "network": slot.name,
                    "endpointId": ep_key,
                    "ok": true,
                    "remoteApplied": remote_applied,
                    "remoteDeleted": remote_deleted,
                    "remoteSkipped": remote_skipped,
                    "localApplied": stats.applied,
                    "localDeleted": stats.deleted,
                    "localSkipped": stats.skipped,
                }));
            }
            Err(error) => {
                let err_text = format!("{error:#}");
                let now = now_ms();
                let _ = mutate_state(&hub.store, |state| {
                    state.last_env_sync_peers.insert(
                        ep_key.clone(),
                        PeerSyncSummary {
                            synced_at_ms: now,
                            applied: 0,
                            deleted: 0,
                            skipped: 0,
                            error: Some(err_text.clone()),
                        },
                    );
                    Ok(())
                });
                if target_computer.is_some() {
                    return Err(ProfileSyncError::bad("remote_unreachable", err_text));
                }
                peer_results.push(json!({
                    "computer": peer.name,
                    "network": slot.name,
                    "endpointId": ep_key,
                    "ok": false,
                    "error": err_text,
                }));
            }
        }
    }

    let state_after = read_state(&hub.store);
    Ok(json!({
        "autoSyncEnv": state_after.auto_sync_env,
        "versionClock": state_after.version_clock,
        "sentItems": outbound_items.len(),
        "excludedOAuthProfiles": excluded_oauth_count,
        "localApplied": total_applied,
        "localDeleted": total_deleted,
        "localSkipped": total_skipped,
        "peers": peer_results,
    }))
}

async fn handle_env_sync(
    hub: &Arc<Hub>,
    peer_endpoint_id: &str,
    sender_computer_id: &str,
    sender_version_clock: u64,
    items: Vec<EnvSyncItem>,
) -> Result<WireResponse> {
    validate_incoming_env_items(&items)?;
    let needs_vault = items.iter().any(|it| !it.deleted)
        || login_profiles::all(&hub.store).into_iter().any(|p| p.kind == Kind::ApiKey);
    if needs_vault {
        crate::market::vault::unlock(hub.clone()).await?;
    }

    let local_cid = hub.identity.computer_id();
    reconcile_local_env_metadata(&hub.store, &local_cid, needs_vault)?;

    let incoming_index: HashMap<String, (u64, i64, String)> = items
        .iter()
        .map(|it| (it.profile_id.clone(), (it.version, it.updated_at_ms, it.origin_computer_id.clone())))
        .collect();

    let stats = apply_incoming_env_items(hub, &items, sender_version_clock)?;
    let state_after = read_state(&hub.store);
    hub.profile_sync.mark_peer_synced(peer_endpoint_id, state_after.version_clock);

    // Send back only ApiKey records that are strictly newer than what sender sent, or missing from sender's list.
    let all_local = build_outbound_env_items(&hub.store, &state_after, None)?;
    let return_items: Vec<EnvSyncItem> = all_local
        .into_iter()
        .filter(|it| match incoming_index.get(&it.profile_id) {
            None => true,
            Some((s_ver, s_ts, s_cid)) => {
                compare_env_order(it.version, it.updated_at_ms, &it.origin_computer_id, *s_ver, *s_ts, s_cid)
                    == Ordering::Greater
            }
        })
        .collect();

    let now = now_ms();
    let _ = mutate_state(&hub.store, |state| {
        state.last_env_sync_ms = Some(now);
        state.last_env_sync_peers.insert(
            peer_endpoint_id.to_owned(),
            PeerSyncSummary {
                synced_at_ms: now,
                applied: stats.applied,
                deleted: stats.deleted,
                skipped: stats.skipped,
                error: None,
            },
        );
        Ok(())
    });
    let _ = sender_computer_id;

    Ok(WireResponse::EnvSync {
        receiver_computer_id: local_cid,
        receiver_version_clock: state_after.version_clock,
        applied: stats.applied,
        deleted: stats.deleted,
        skipped: stats.skipped,
        items: return_items,
    })
}

// MARK: OAuth Portable Spec, Keychain Guard, Path / Symlink Validation & Atomic Write

#[derive(Clone, Copy)]
enum ContentCheck {
    NonEmptyJsonObject,
    CodexAuthJson,
    NonEmptyText,
    NonEmptyBytes,
}

struct PortableSpec {
    required_all: &'static [&'static str],
    required_any_of: &'static [&'static str],
    optional: &'static [&'static str],
    content_check: ContentCheck,
    keychain_hint: &'static str,
}

impl PortableSpec {
    fn allows(&self, rel_path: &str) -> bool {
        self.required_all.contains(&rel_path)
            || self.required_any_of.contains(&rel_path)
            || self.optional.contains(&rel_path)
    }
}

fn portable_spec(agent: &str) -> Result<PortableSpec> {
    match agent {
        "claude" => Ok(PortableSpec {
            required_all: &[".credentials.json"],
            required_any_of: &[],
            optional: &[".claude.json"],
            content_check: ContentCheck::NonEmptyJsonObject,
            keychain_hint: "Claude OAuth credentials appear to live in the OS Keychain rather than '.credentials.json'. Enable portable file storage in this profile slot and sign in again before pushing.",
        }),
        "codex" => Ok(PortableSpec {
            required_all: &["auth.json"],
            required_any_of: &[],
            optional: &[],
            content_check: ContentCheck::CodexAuthJson,
            keychain_hint: "Codex credentials are bound to OS keyring storage rather than a portable 'auth.json' file. Set `cli_auth_credentials_store = \"file\"` and sign in again before pushing.",
        }),
        "gemini" => Ok(PortableSpec {
            required_all: &[".gemini/oauth_creds.json"],
            required_any_of: &[],
            optional: &[".gemini/google_accounts.json"],
            content_check: ContentCheck::NonEmptyJsonObject,
            keychain_hint: "Gemini OAuth credentials are not stored in '.gemini/oauth_creds.json' (encrypted keychain storage may be active). Ensure GEMINI_FORCE_ENCRYPTED_FILE_STORAGE=false and sign in again before pushing.",
        }),
        "antigravity" => Ok(PortableSpec {
            required_all: &[],
            required_any_of: &[
                "antigravity-acp/antigravity-oauth-token",
                "antigravity-acp/jetski-cli-oauth-token",
                "antigravity-acp/acp_token.json",
                "antigravity-acp/acp_business_token.json",
            ],
            optional: &["antigravity-acp/cache/acp-auth-state.json", "antigravity-acp/settings.json"],
            content_check: ContentCheck::NonEmptyBytes,
            keychain_hint: "Antigravity OAuth tokens are missing from portable files under 'antigravity-acp/'. Ensure AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1 and AGY_ACP_FORCE_FILE_TOKEN_STORAGE=1 and sign in again before pushing.",
        }),
        "opencode" => Ok(PortableSpec {
            required_all: &["data/opencode/auth.json"],
            required_any_of: &[],
            optional: &[],
            content_check: ContentCheck::NonEmptyJsonObject,
            keychain_hint: "OpenCode OAuth credentials are missing from portable 'data/opencode/auth.json'; sign in again using file storage before pushing.",
        }),
        "pi" => Ok(PortableSpec {
            required_all: &["auth.json"],
            required_any_of: &[],
            optional: &[],
            content_check: ContentCheck::NonEmptyJsonObject,
            keychain_hint: "Pi OAuth credentials are missing from portable 'auth.json'; sign in again using file storage before pushing.",
        }),
        "devin" => Ok(PortableSpec {
            required_all: &["data/devin/credentials.toml"],
            required_any_of: &[],
            optional: &[],
            content_check: ContentCheck::NonEmptyText,
            keychain_hint: "Devin OAuth credentials are missing from portable 'data/devin/credentials.toml'; sign in again before pushing.",
        }),
        _ => Err(ProfileSyncError::bad(
            "agent_mismatch",
            format!("agent '{agent}' does not support portable OAuth slots"),
        )),
    }
}

fn validate_oauth_rel_path(spec: &PortableSpec, rel_path: &str) -> Result<()> {
    if rel_path.is_empty()
        || rel_path.len() > MAX_REL_PATH_LEN
        || rel_path.contains(['\0', '\\', ':'])
        || rel_path.starts_with('/')
    {
        return Err(ProfileSyncError::bad("invalid_path", format!("invalid relative path '{rel_path}'")));
    }
    let mut has_component = false;
    for comp in Path::new(rel_path).components() {
        match comp {
            Component::Normal(_) => has_component = true,
            _ => {
                return Err(ProfileSyncError::bad(
                    "invalid_path",
                    format!("path traversal or non-relative component rejected: '{rel_path}'"),
                ));
            }
        }
    }
    if !has_component || !spec.allows(rel_path) {
        return Err(ProfileSyncError::bad(
            "invalid_path",
            format!("file '{rel_path}' is not in the allowed OAuth credential allowlist"),
        ));
    }
    Ok(())
}

fn reject_if_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ProfileSyncError::bad(
            "symlink_not_allowed",
            format!("refusing to follow symlink at '{}'", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow!("checking {}: {e}", path.display())),
    }
}

fn check_slot_root_no_symlinks(slots_root: &Path, agent: &str, slot_dir: &Path) -> Result<()> {
    reject_if_symlink(slots_root)?;
    reject_if_symlink(&slots_root.join(agent))?;
    reject_if_symlink(slot_dir)?;
    Ok(())
}

fn check_no_symlink_chain(slot_dir: &Path, rel_path: &str) -> Result<PathBuf> {
    let mut cur = slot_dir.to_path_buf();
    let comps: Vec<_> = Path::new(rel_path).components().collect();
    for (idx, comp) in comps.iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Err(ProfileSyncError::bad("invalid_path", format!("invalid path component in '{rel_path}'")));
        };
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(ProfileSyncError::bad(
                        "symlink_not_allowed",
                        format!("symlink detected in OAuth slot path '{rel_path}'"),
                    ));
                }
                let is_last = idx + 1 == comps.len();
                if !is_last && !meta.is_dir() {
                    return Err(ProfileSyncError::bad("invalid_path", format!("parent of '{rel_path}' is not a dir")));
                }
                if is_last && meta.is_dir() {
                    return Err(ProfileSyncError::bad("invalid_path", format!("'{rel_path}' is a directory")));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow!("inspecting OAuth slot path '{rel_path}': {e}")),
        }
    }
    Ok(cur)
}

fn check_portable_credential_content(check: ContentCheck, rel_path: &str, bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.is_empty() {
        return Err("empty file");
    }
    match check {
        ContentCheck::NonEmptyBytes => {
            if Path::new(rel_path).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json")) {
                let val: Value = serde_json::from_slice(bytes).map_err(|_| "invalid JSON")?;
                match &val {
                    Value::Object(map) if !map.is_empty() => Ok(()),
                    Value::String(s) if !s.trim().is_empty() => Ok(()),
                    _ => Err("empty JSON credential"),
                }
            } else if bytes.iter().all(u8::is_ascii_whitespace) {
                Err("whitespace-only token")
            } else {
                Ok(())
            }
        }
        ContentCheck::NonEmptyText => {
            if bytes.iter().all(u8::is_ascii_whitespace) {
                Err("empty text file")
            } else {
                Ok(())
            }
        }
        ContentCheck::NonEmptyJsonObject => {
            let val: Value = serde_json::from_slice(bytes).map_err(|_| "invalid JSON")?;
            if val.as_object().is_some_and(|m| !m.is_empty()) { Ok(()) } else { Err("empty JSON object") }
        }
        ContentCheck::CodexAuthJson => {
            let val: Value = serde_json::from_slice(bytes).map_err(|_| "invalid JSON")?;
            let Some(obj) = val.as_object() else {
                return Err("not a JSON object");
            };
            if obj.get("auth_mode").and_then(Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("keyring")) {
                return Err("keyring");
            }
            let has_tokens = match obj.get("tokens") {
                Some(Value::Object(t)) => !t.is_empty(),
                Some(Value::String(s)) => !s.trim().is_empty(),
                _ => false,
            };
            let has_api_key = obj.get("OPENAI_API_KEY").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
            if has_tokens || has_api_key { Ok(()) } else { Err("missing tokens in auth.json") }
        }
    }
}

fn codex_uses_keyring_config(slot_dir: &Path) -> bool {
    let cfg_path = slot_dir.join("config.toml");
    // `codync_agent::accounts::slot::share` symlinks `config.toml` from `~/.codex/config.toml`,
    // and `config.toml` is never exported in `OAuthBundleFile`, so read it directly here while
    // keeping symlink-chain rejection on actual credential files (`auth.json`).
    if fs::symlink_metadata(&cfg_path).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    let Ok(text) = fs::read_to_string(&cfg_path) else {
        return false;
    };
    let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
        return false;
    };
    doc.get("cli_auth_credentials_store")
        .and_then(toml_edit::Item::as_str)
        .is_some_and(|v| v.eq_ignore_ascii_case("keyring"))
}

fn has_keychain_evidence(profile: &Profile, slot_dir: &Path) -> bool {
    if profile.account.signed_in {
        return true;
    }
    match profile.account.agent.as_str() {
        "claude" => check_no_symlink_chain(slot_dir, ".claude.json")
            .ok()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .is_some_and(|v| v.get("oauthAccount").is_some()),
        "codex" => {
            codex_uses_keyring_config(slot_dir)
                || check_no_symlink_chain(slot_dir, "auth.json")
                    .ok()
                    .and_then(|p| fs::read(p).ok())
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .is_some_and(|v| {
                        v.get("auth_mode").and_then(Value::as_str).is_some_and(|m| m.eq_ignore_ascii_case("keyring"))
                    })
        }
        "gemini" => check_no_symlink_chain(slot_dir, ".gemini/google_accounts.json").ok().is_some_and(|p| p.is_file()),
        "antigravity" => ["antigravity-acp/settings.json", "antigravity-acp/cache/acp-auth-state.json"]
            .iter()
            .any(|rel| check_no_symlink_chain(slot_dir, rel).ok().is_some_and(|p| p.is_file())),
        _ => false,
    }
}

fn collect_portable_oauth_bundle(slots_root: &Path, profile: &Profile) -> Result<Vec<OAuthBundleFile>> {
    let agent = profile.account.agent.as_str();
    let spec = portable_spec(agent)?;
    let slot_dir =
        profile.account.slot(slots_root).map_err(|e| ProfileSyncError::bad("invalid_profile_id", e.to_string()))?;
    check_slot_root_no_symlinks(slots_root, agent, &slot_dir)?;

    if !slot_dir.exists() {
        if has_keychain_evidence(profile, &slot_dir) {
            return Err(ProfileSyncError::bad("keychain_not_portable", spec.keychain_hint));
        }
        return Err(ProfileSyncError::bad(
            "credentials_missing",
            "This OAuth login profile has no credential directory on disk. Sign in locally first before pushing.",
        ));
    }

    let mut collected: Vec<(String, Vec<u8>)> = Vec::new();
    let mut keyring_stub = false;

    for &rel in spec.required_all {
        let path = check_no_symlink_chain(&slot_dir, rel)?;
        match fs::read(&path) {
            Ok(bytes) => match check_portable_credential_content(spec.content_check, rel, &bytes) {
                Ok(()) => collected.push((rel.to_owned(), bytes)),
                Err("keyring") => keyring_stub = true,
                Err(_) => {
                    if has_keychain_evidence(profile, &slot_dir) {
                        return Err(ProfileSyncError::bad("keychain_not_portable", spec.keychain_hint));
                    }
                    return Err(ProfileSyncError::bad(
                        "credentials_missing",
                        format!("OAuth credential file '{rel}' is incomplete or empty; sign in again before pushing."),
                    ));
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if keyring_stub || has_keychain_evidence(profile, &slot_dir) {
                    return Err(ProfileSyncError::bad("keychain_not_portable", spec.keychain_hint));
                }
                return Err(ProfileSyncError::bad(
                    "credentials_missing",
                    "This OAuth login profile has no portable credentials in its slot. Sign in locally first before pushing.",
                ));
            }
            Err(e) => return Err(anyhow!("reading OAuth slot file '{rel}': {e}")),
        }
    }

    if !spec.required_any_of.is_empty() {
        let mut found_any = false;
        for &rel in spec.required_any_of {
            let path = check_no_symlink_chain(&slot_dir, rel)?;
            match fs::read(&path) {
                Ok(bytes) => {
                    if check_portable_credential_content(spec.content_check, rel, &bytes).is_ok() {
                        collected.push((rel.to_owned(), bytes));
                        found_any = true;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(anyhow!("reading OAuth slot file '{rel}': {e}")),
            }
        }
        if !found_any {
            if has_keychain_evidence(profile, &slot_dir) {
                return Err(ProfileSyncError::bad("keychain_not_portable", spec.keychain_hint));
            }
            return Err(ProfileSyncError::bad(
                "credentials_missing",
                "This OAuth login profile has no portable token file in its slot. Sign in locally first before pushing.",
            ));
        }
    }

    if keyring_stub {
        return Err(ProfileSyncError::bad("keychain_not_portable", spec.keychain_hint));
    }

    for &rel in spec.optional {
        let path = check_no_symlink_chain(&slot_dir, rel)?;
        match fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => collected.push((rel.to_owned(), bytes)),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow!("reading optional OAuth file '{rel}': {e}")),
        }
    }

    if collected.is_empty() || collected.len() > MAX_OAUTH_FILES {
        return Err(ProfileSyncError::bad(
            "payload_too_large",
            format!("OAuth bundle file count must be 1–{MAX_OAUTH_FILES}"),
        ));
    }

    let mut total_bytes = 0usize;
    let mut out = Vec::with_capacity(collected.len());
    for (rel_path, bytes) in collected {
        if bytes.len() > MAX_OAUTH_FILE_BYTES {
            return Err(ProfileSyncError::bad(
                "payload_too_large",
                format!("OAuth file '{rel_path}' exceeds {MAX_OAUTH_FILE_BYTES} bytes"),
            ));
        }
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_OAUTH_BUNDLE_BYTES {
            return Err(ProfileSyncError::bad(
                "payload_too_large",
                format!("OAuth bundle total exceeds {MAX_OAUTH_BUNDLE_BYTES} bytes"),
            ));
        }
        out.push(OAuthBundleFile { rel_path, sha256: sha256_hex(&bytes), content_b64: STANDARD.encode(&bytes) });
    }
    Ok(out)
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    reject_if_symlink(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(ProfileSyncError::bad("invalid_path", format!("'{}' is not a directory", path.display())));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
        }
        Err(e) => return Err(anyhow!("reading {}: {e}", path.display())),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("setting 0700 permissions on {}", path.display()))?;
    }
    Ok(())
}

/// Cleans up any staged `.codync-sync-*.tmp` files on early return before atomic commit.
struct TempFilesGuard(Vec<PathBuf>);

impl TempFilesGuard {
    fn disarm(&mut self) {
        self.0.clear();
    }
}

impl Drop for TempFilesGuard {
    fn drop(&mut self) {
        for tmp in &self.0 {
            let _ = fs::remove_file(tmp);
        }
    }
}

fn write_and_sync_file(file: &mut fs::File, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

fn write_oauth_bundle_atomic(
    slots_root: &Path,
    agent: &str,
    slot_id: &str,
    files: &[OAuthBundleFile],
) -> Result<(usize, usize)> {
    write_oauth_bundle_atomic_with(slots_root, agent, slot_id, files, write_and_sync_file)
}

fn write_oauth_bundle_atomic_with<F>(
    slots_root: &Path,
    agent: &str,
    slot_id: &str,
    files: &[OAuthBundleFile],
    mut stage_write: F,
) -> Result<(usize, usize)>
where
    F: FnMut(&mut fs::File, &[u8]) -> std::io::Result<()>,
{
    let spec = portable_spec(agent)?;
    validate_oauth_slot_id(slot_id)?;
    if files.is_empty() || files.len() > MAX_OAUTH_FILES {
        return Err(ProfileSyncError::bad(
            "payload_too_large",
            format!("OAuth bundle must contain 1–{MAX_OAUTH_FILES} files"),
        ));
    }

    // Pass 1: Validate paths, sizes, base64, SHA-256 digests, and credential structure in memory
    // before touching the filesystem so rejected bundles leave no empty directories behind.
    let mut seen_paths = BTreeSet::new();
    let mut total_bytes = 0usize;
    let mut validated: Vec<(&str, Vec<u8>)> = Vec::with_capacity(files.len());
    let mut satisfied_required_any = spec.required_any_of.is_empty();
    let mut present_paths = BTreeSet::new();

    for file in files {
        validate_oauth_rel_path(&spec, &file.rel_path)?;
        if !seen_paths.insert(file.rel_path.clone()) {
            return Err(ProfileSyncError::bad(
                "invalid_path",
                format!("duplicate file '{}' in OAuth bundle", file.rel_path),
            ));
        }
        let raw = STANDARD.decode(&file.content_b64).map_err(|_| {
            ProfileSyncError::bad("invalid_path", format!("invalid base64 payload for '{}'", file.rel_path))
        })?;
        if raw.is_empty() || raw.len() > MAX_OAUTH_FILE_BYTES {
            return Err(ProfileSyncError::bad(
                "payload_too_large",
                format!("OAuth file '{}' size out of bounds (1–{MAX_OAUTH_FILE_BYTES})", file.rel_path),
            ));
        }
        total_bytes = total_bytes.saturating_add(raw.len());
        if total_bytes > MAX_OAUTH_BUNDLE_BYTES {
            return Err(ProfileSyncError::bad(
                "payload_too_large",
                format!("OAuth bundle total exceeds {MAX_OAUTH_BUNDLE_BYTES} bytes"),
            ));
        }
        if sha256_hex(&raw) != file.sha256 {
            return Err(ProfileSyncError::bad("invalid_path", format!("checksum mismatch for '{}'", file.rel_path)));
        }
        if spec.required_all.contains(&file.rel_path.as_str()) || spec.required_any_of.contains(&file.rel_path.as_str())
        {
            if let Err(reason) = check_portable_credential_content(spec.content_check, &file.rel_path, &raw) {
                return Err(ProfileSyncError::bad(
                    "invalid_path",
                    format!("OAuth credential file '{}' failed validation: {reason}", file.rel_path),
                ));
            }
            if spec.required_any_of.contains(&file.rel_path.as_str()) {
                satisfied_required_any = true;
            }
        }
        present_paths.insert(file.rel_path.as_str());
        validated.push((file.rel_path.as_str(), raw));
    }

    for &req in spec.required_all {
        if !present_paths.contains(req) {
            return Err(ProfileSyncError::bad(
                "credentials_missing",
                format!("OAuth bundle missing required credential file '{req}'"),
            ));
        }
    }
    if !satisfied_required_any {
        return Err(ProfileSyncError::bad("credentials_missing", "OAuth bundle missing any required token file"));
    }

    // Pass 2: Pre-check existing roots and target chains for symlinks before creating directories.
    let agent_dir = slots_root.join(agent);
    let slot_dir = agent_dir.join(slot_id);
    check_slot_root_no_symlinks(slots_root, agent, &slot_dir)?;
    for (rel_path, _) in &validated {
        check_no_symlink_chain(&slot_dir, rel_path)?;
    }

    ensure_private_dir(slots_root)?;
    ensure_private_dir(&agent_dir)?;
    ensure_private_dir(&slot_dir)?;
    let canonical_slot =
        fs::canonicalize(&slot_dir).with_context(|| format!("canonicalizing {}", slot_dir.display()))?;

    let mut decoded_files: Vec<(PathBuf, Vec<u8>)> = Vec::with_capacity(validated.len());
    for (rel_path, raw) in validated {
        let target = check_no_symlink_chain(&slot_dir, rel_path)?;
        let parent = target.parent().context("OAuth file missing parent directory")?;
        let mut cur = slot_dir.clone();
        if let Ok(rel_parent) = parent.strip_prefix(&slot_dir) {
            for comp in rel_parent.components() {
                let Component::Normal(seg) = comp else {
                    return Err(ProfileSyncError::bad("invalid_path", "invalid parent component"));
                };
                cur.push(seg);
                ensure_private_dir(&cur)?;
            }
        }
        let canonical_parent =
            fs::canonicalize(parent).with_context(|| format!("canonicalizing {}", parent.display()))?;
        if !canonical_parent.starts_with(&canonical_slot) {
            return Err(ProfileSyncError::bad("invalid_path", "OAuth file escapes target slot directory"));
        }
        decoded_files.push((target, raw));
    }

    // Phase 1: Stage every file into sibling private temp files (`0600`) and fsync before any rename.
    // Register each newly created temp file immediately in `guard` so failures during `set_permissions`,
    // `write_all`, `sync_all`, or `rename` never leave partial credentials on disk.
    let mut guard = TempFilesGuard(Vec::with_capacity(decoded_files.len()));
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(decoded_files.len());
    for (target, bytes) in &decoded_files {
        let parent = target.parent().context("missing parent dir")?;
        let tmp = parent.join(format!(".codync-sync-{}.tmp", uuid::Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp).with_context(|| format!("staging {}", tmp.display()))?;
        guard.0.push(tmp.clone());
        stage_write(&mut f, bytes)?;
        drop(f);
        staged.push((tmp, target.clone()));
    }

    // Phase 2: Re-verify target is not a symlink and commit atomically via rename.
    for (tmp, target) in &staged {
        reject_if_symlink(target)?;
        fs::rename(tmp, target).with_context(|| format!("committing {}", target.display()))?;
    }
    guard.disarm();

    Ok((decoded_files.len(), total_bytes))
}

// MARK: OAuth One-Shot Push & Exclusive Ownership Management

/// Explicitly pushes an OAuth (`Kind::Account`) login profile's portable credentials once to a target
/// online computer slot, then locks the local profile as `Delegated` to prevent dual-device token kicking.
pub async fn push_oauth(
    hub: &Arc<Hub>,
    profile_id: &str,
    target_computer: &str,
    target_slot_id: Option<&str>,
    overwrite: bool,
) -> Result<Value> {
    let profile = login_profiles::find(&hub.store, profile_id)?;
    if profile.kind != Kind::Account {
        return Err(ProfileSyncError::bad(
            "not_oauth_profile",
            "API key profiles use automatic E2E sync (`syncLoginProfilesEnv`), not one-shot OAuth push",
        ));
    }
    let _slot_guard = hub.profile_sync.try_acquire_oauth_slot(&profile.account.agent, profile_id)?;
    if login_profiles::is_running_or_removing(profile_id) || hub.terms.signing_in(profile_id) {
        return Err(ProfileSyncError::conflict(
            "slot_in_use",
            "An agent process or sign-in terminal is currently using this OAuth profile; wait until it finishes",
        ));
    }
    if let Some(assigned) = delegated_target(&hub.store, profile_id) {
        return Err(ProfileSyncError::conflict(
            "already_delegated",
            format!("OAuth profile '{profile_id}' is already delegated to '{assigned}'; reclaim ownership first"),
        ));
    }

    let dest_slot_id = target_slot_id.unwrap_or(profile_id);
    validate_oauth_slot_id(dest_slot_id)?;

    let (slot, peer) = hub
        .network
        .resolve_profile_sync_peer(target_computer)
        .map_err(|e| ProfileSyncError::bad("peer_unavailable", format!("{e:#}")))?;

    let slots_root = hub.profile_sync.slots_dir();
    let profile_clone = profile.clone();
    let files =
        tokio::task::spawn_blocking(move || collect_portable_oauth_bundle(&slots_root, &profile_clone)).await??;
    let file_count = files.len();

    let local_cid = hub.identity.computer_id();
    let req = WireRequest::OAuthPush {
        protocol_version: PROTOCOL_VERSION,
        sender_computer_id: local_cid,
        source_profile_id: profile.account.id.clone(),
        target_slot_id: dest_slot_id.to_owned(),
        agent: profile.account.agent.clone(),
        label: profile.account.label.clone(),
        email: profile.account.email.clone(),
        overwrite,
        files,
    };
    let raw_resp = slot
        .node
        .profile_sync_call(&peer.name, serde_json::to_value(&req)?, RPC_TIMEOUT)
        .await
        .map_err(|e| ProfileSyncError::bad("remote_rejected", format!("{e:#}")))?;

    let parsed: WireResponse = serde_json::from_value(raw_resp).map_err(|e| {
        ProfileSyncError::bad("remote_rejected", format!("invalid OAuth push acknowledgement from {}: {e}", peer.name))
    })?;
    let WireResponse::OAuthPush {
        receiver_computer_id,
        target_slot_id: landed_slot_id,
        files_written,
        bytes_written,
        signed_in,
        email,
    } = parsed
    else {
        return Err(ProfileSyncError::bad("remote_rejected", "unexpected response type to OAuth push"));
    };

    let now = now_ms();
    let ownership = OAuthOwnership {
        state: OwnershipState::Delegated,
        assigned_computer: Some(peer.name.clone()),
        assigned_computer_id: Some(receiver_computer_id.clone()),
        assigned_endpoint_id: Some(peer.id.to_string()),
        remote_slot_id: Some(landed_slot_id.clone()),
        source_computer: None,
        source_computer_id: None,
        pushed_at_ms: Some(now),
        reclaimed_at_ms: None,
    };
    mutate_state(&hub.store, |state| {
        state.oauth_ownership.insert(profile_id.to_owned(), ownership.clone());
        Ok(())
    })?;
    crate::usage::login_profiles_changed(hub);

    Ok(json!({
        "pushed": true,
        "profileId": profile_id,
        "targetComputer": peer.name,
        "targetComputerId": receiver_computer_id,
        "targetEndpointId": peer.id.to_string(),
        "targetSlotId": landed_slot_id,
        "filesPushed": file_count,
        "filesWritten": files_written,
        "bytesWritten": bytes_written,
        "signedIn": signed_in,
        "email": email,
        "ownership": ownership,
    }))
}

async fn handle_oauth_push(hub: &Arc<Hub>, req: ProfileSyncRequest, push: WireRequest) -> Result<WireResponse> {
    let WireRequest::OAuthPush { sender_computer_id, target_slot_id, agent, label, email, overwrite, files, .. } = push
    else {
        bail!("internal mismatch");
    };

    let agent_norm = codync_agent::backends::agent_id(&agent).to_owned();
    let _ = portable_spec(&agent_norm)?;
    validate_oauth_slot_id(&target_slot_id)?;
    let _slot_guard = hub.profile_sync.try_acquire_oauth_slot(&agent_norm, &target_slot_id)?;

    if login_profiles::is_running_or_removing(&target_slot_id) || hub.terms.signing_in(&target_slot_id) {
        return Err(ProfileSyncError::conflict(
            "slot_in_use",
            format!("target OAuth slot '{target_slot_id}' is currently running or signing in"),
        ));
    }

    if let Ok(existing) = login_profiles::find(&hub.store, &target_slot_id) {
        if existing.kind != Kind::Account {
            return Err(ProfileSyncError::bad(
                "kind_mismatch",
                format!("target slot '{target_slot_id}' on receiver is an API key profile, not OAuth"),
            ));
        }
        if existing.account.agent != agent_norm {
            return Err(ProfileSyncError::bad(
                "agent_mismatch",
                format!(
                    "target slot '{target_slot_id}' belongs to '{}', cannot receive '{agent_norm}'",
                    existing.account.agent
                ),
            ));
        }
        if existing.account.signed_in && !overwrite {
            return Err(ProfileSyncError::conflict(
                "slot_occupied",
                format!(
                    "target OAuth slot '{target_slot_id}' already holds a signed-in account (pass overwrite=true to replace)"
                ),
            ));
        }
    }

    let slots_root = hub.profile_sync.slots_dir();
    let agent_for_write = agent_norm.clone();
    let slot_for_write = target_slot_id.clone();
    let (files_written, bytes_written) = tokio::task::spawn_blocking(move || {
        write_oauth_bundle_atomic(&slots_root, &agent_for_write, &slot_for_write, &files)
    })
    .await??;

    let slot_dir = hub.profile_sync.slots_dir().join(&agent_norm).join(&target_slot_id);
    let derived_email = codync_agent::accounts::agent(&agent_norm).and_then(|a| a.identity(&slot_dir)).or(email);

    let account = login_profiles::change(&hub.store, |profiles| {
        if let Some(existing) = profiles.iter_mut().find(|p| p.account.id == target_slot_id) {
            if let Some(lbl) = &label {
                existing.account.label = Some(lbl.clone());
            }
            existing.account.email.clone_from(&derived_email);
            existing.account.signed_in = true;
            Ok(existing.account.clone())
        } else {
            let others: Vec<Account> = profiles.iter().map(|p| p.account.clone()).collect();
            let mut acc = Account::new(target_slot_id.clone(), &agent_norm, &others);
            acc.label.clone_from(&label);
            acc.email.clone_from(&derived_email);
            acc.signed_in = true;
            profiles.push(Profile { account: acc.clone(), kind: Kind::Account, vars: Vec::new() });
            Ok(acc)
        }
    })?;

    if let Err(error) = login_profiles::share_account(&hub.profile_sync.slots_dir(), &account).await {
        tracing::warn!(slot = %target_slot_id, error = format!("{error:#}"), "best-effort slot setup sharing failed after OAuth push");
    }
    codync_agent::backends::clear_prompt_refused(&target_slot_id);

    mutate_state(&hub.store, |state| {
        state.oauth_ownership.insert(
            target_slot_id.clone(),
            OAuthOwnership {
                state: OwnershipState::RemoteReceived,
                assigned_computer: None,
                assigned_computer_id: None,
                assigned_endpoint_id: None,
                remote_slot_id: None,
                source_computer: Some(req.computer.clone()),
                source_computer_id: Some(sender_computer_id.clone()),
                pushed_at_ms: Some(now_ms()),
                reclaimed_at_ms: None,
            },
        );
        Ok(())
    })?;
    crate::usage::login_profiles_changed(hub);

    Ok(WireResponse::OAuthPush {
        receiver_computer_id: hub.identity.computer_id(),
        target_slot_id,
        files_written,
        bytes_written,
        signed_in: true,
        email: derived_email,
    })
}

/// Switches or reclaims OAuth slot ownership (`"reclaim"` or `"release"`).
pub async fn set_oauth_ownership(
    hub: &Arc<Hub>,
    profile_id: &str,
    action: &str,
    target_computer: Option<&str>,
    force: bool,
    clear_remote: bool,
) -> Result<Value> {
    let profile = login_profiles::find(&hub.store, profile_id)?;
    if profile.kind != Kind::Account {
        return Err(ProfileSyncError::bad(
            "not_oauth_profile",
            "Only OAuth/account login profiles use exclusive slot ownership",
        ));
    }
    let _slot_guard = hub.profile_sync.try_acquire_oauth_slot(&profile.account.agent, profile_id)?;

    match action {
        "reclaim" => {
            let existing = read_state(&hub.store).oauth_ownership.get(profile_id).cloned().unwrap_or_default();
            let mut remote_released = false;
            let mut remote_error: Option<String> = None;

            if existing.state == OwnershipState::Delegated {
                let remote_slot_id = existing.remote_slot_id.clone().unwrap_or_else(|| profile_id.to_owned());
                let peer_target = existing
                    .assigned_endpoint_id
                    .as_deref()
                    .or(existing.assigned_computer.as_deref())
                    .or(target_computer);

                if let Some(target) = peer_target {
                    match hub.network.resolve_profile_sync_peer(target) {
                        Ok((slot, peer)) => {
                            let req = WireRequest::OAuthRelease {
                                protocol_version: PROTOCOL_VERSION,
                                sender_computer_id: hub.identity.computer_id(),
                                slot_id: remote_slot_id,
                                clear_credentials: clear_remote,
                            };
                            match slot
                                .node
                                .profile_sync_call(&peer.name, serde_json::to_value(&req)?, RPC_TIMEOUT)
                                .await
                            {
                                Ok(_) => remote_released = true,
                                Err(e) if force => remote_error = Some(format!("{e:#}")),
                                Err(e) => {
                                    return Err(ProfileSyncError::bad(
                                        "remote_unreachable",
                                        format!(
                                            "couldn't release remote OAuth slot on '{}': {e:#} (pass force=true to reclaim locally anyway)",
                                            peer.name
                                        ),
                                    ));
                                }
                            }
                        }
                        Err(e) if force => remote_error = Some(format!("{e:#}")),
                        Err(e) => {
                            return Err(ProfileSyncError::bad(
                                "remote_unreachable",
                                format!(
                                    "assigned computer '{target}' is unreachable: {e:#} (pass force=true to reclaim locally anyway)"
                                ),
                            ));
                        }
                    }
                }
            }

            let now = now_ms();
            let next = OAuthOwnership {
                state: OwnershipState::LocalActive,
                assigned_computer: None,
                assigned_computer_id: None,
                assigned_endpoint_id: None,
                remote_slot_id: None,
                source_computer: existing.source_computer,
                source_computer_id: existing.source_computer_id,
                pushed_at_ms: existing.pushed_at_ms,
                reclaimed_at_ms: Some(now),
            };
            mutate_state(&hub.store, |state| {
                state.oauth_ownership.insert(profile_id.to_owned(), next.clone());
                Ok(())
            })?;
            crate::usage::login_profiles_changed(hub);

            Ok(json!({
                "profileId": profile_id,
                "action": "reclaim",
                "usableLocally": true,
                "remoteReleased": remote_released,
                "remoteWarning": remote_error,
                "ownership": next,
            }))
        }
        "release" => {
            if login_profiles::is_running_or_removing(profile_id) || hub.terms.signing_in(profile_id) {
                return Err(ProfileSyncError::conflict(
                    "slot_in_use",
                    "An agent process or sign-in terminal is currently using this OAuth profile; wait until it finishes",
                ));
            }
            let assigned = target_computer.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("remote").to_owned();
            let existing = read_state(&hub.store).oauth_ownership.get(profile_id).cloned().unwrap_or_default();
            let next = OAuthOwnership {
                state: OwnershipState::Delegated,
                assigned_computer: Some(assigned),
                assigned_computer_id: existing.assigned_computer_id,
                assigned_endpoint_id: existing.assigned_endpoint_id,
                remote_slot_id: existing.remote_slot_id,
                source_computer: existing.source_computer,
                source_computer_id: existing.source_computer_id,
                pushed_at_ms: existing.pushed_at_ms.or_else(|| Some(now_ms())),
                reclaimed_at_ms: existing.reclaimed_at_ms,
            };
            mutate_state(&hub.store, |state| {
                state.oauth_ownership.insert(profile_id.to_owned(), next.clone());
                Ok(())
            })?;
            crate::usage::login_profiles_changed(hub);

            Ok(json!({
                "profileId": profile_id,
                "action": "release",
                "usableLocally": false,
                "ownership": next,
            }))
        }
        other => Err(ProfileSyncError::bad(
            "invalid_path",
            format!("unknown OAuth ownership action '{other}': expected 'reclaim' or 'release'"),
        )),
    }
}

fn clear_slot_credentials(slots_root: &Path, agent: &str, slot_id: &str) -> Result<bool> {
    let spec = portable_spec(agent)?;
    let slot_dir = slots_root.join(agent).join(slot_id);
    if !slot_dir.exists() {
        return Ok(false);
    }
    check_slot_root_no_symlinks(slots_root, agent, &slot_dir)?;
    let mut cleared = false;
    for &rel in spec.required_all.iter().chain(spec.required_any_of.iter()) {
        let path = check_no_symlink_chain(&slot_dir, rel)?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if !meta.file_type().is_symlink() && !meta.is_dir() => {
                fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
                cleared = true;
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow!("checking {rel} during release: {e}")),
        }
    }
    Ok(cleared)
}

async fn handle_oauth_release(hub: &Arc<Hub>, req: ProfileSyncRequest, release: WireRequest) -> Result<WireResponse> {
    let WireRequest::OAuthRelease { sender_computer_id, slot_id, clear_credentials, .. } = release else {
        bail!("internal mismatch");
    };
    validate_oauth_slot_id(&slot_id)?;

    let Ok(profile) = login_profiles::find(&hub.store, &slot_id) else {
        return Ok(WireResponse::OAuthRelease {
            receiver_computer_id: hub.identity.computer_id(),
            slot_id,
            paused: true,
            credentials_cleared: false,
        });
    };
    if profile.kind != Kind::Account {
        return Err(ProfileSyncError::bad("kind_mismatch", format!("slot '{slot_id}' is not an OAuth profile")));
    }
    let _slot_guard = hub.profile_sync.try_acquire_oauth_slot(&profile.account.agent, &slot_id)?;
    if login_profiles::is_running_or_removing(&slot_id) || hub.terms.signing_in(&slot_id) {
        return Err(ProfileSyncError::conflict(
            "slot_in_use",
            format!("OAuth slot '{slot_id}' is currently running or signing in on {}", req.computer),
        ));
    }

    let mut credentials_cleared = false;
    if clear_credentials {
        let slots_root = hub.profile_sync.slots_dir();
        let agent = profile.account.agent.clone();
        let slot_for_clear = slot_id.clone();
        credentials_cleared =
            tokio::task::spawn_blocking(move || clear_slot_credentials(&slots_root, &agent, &slot_for_clear)).await??;

        let _ = login_profiles::change(&hub.store, |profiles| {
            if let Ok(found) = login_profiles::found(profiles, &slot_id) {
                found.account.signed_in = false;
            }
            Ok(())
        });
    }

    mutate_state(&hub.store, |state| {
        state.oauth_ownership.insert(
            slot_id.clone(),
            OAuthOwnership {
                state: OwnershipState::Delegated,
                assigned_computer: Some(req.computer.clone()),
                assigned_computer_id: Some(sender_computer_id.clone()),
                assigned_endpoint_id: Some(req.peer.to_string()),
                remote_slot_id: None,
                source_computer: None,
                source_computer_id: None,
                pushed_at_ms: Some(now_ms()),
                reclaimed_at_ms: None,
            },
        );
        Ok(())
    })?;
    crate::usage::login_profiles_changed(hub);

    Ok(WireResponse::OAuthRelease {
        receiver_computer_id: hub.identity.computer_id(),
        slot_id,
        paused: true,
        credentials_cleared,
    })
}

// MARK: Inbound QUIC dispatcher

/// Handles an authenticated `Request::ProfileSync` from a paired peer in `codync-network`.
pub async fn handle_incoming(hub: &Arc<Hub>, req: ProfileSyncRequest) -> Result<Value> {
    let wire: WireRequest = serde_json::from_value(req.payload.clone())
        .map_err(|e| ProfileSyncError::bad("invalid_path", format!("malformed profile sync request: {e}")))?;

    let protocol_version = match &wire {
        WireRequest::EnvSync { protocol_version, .. }
        | WireRequest::OAuthPush { protocol_version, .. }
        | WireRequest::OAuthRelease { protocol_version, .. } => *protocol_version,
    };
    if protocol_version != PROTOCOL_VERSION {
        return Err(ProfileSyncError::bad(
            "invalid_path",
            format!("unsupported profile sync protocol version {protocol_version}"),
        ));
    }

    tracing::debug!(peer = %req.computer, request = ?wire, "handling inbound profile sync request");

    let resp = match wire {
        WireRequest::EnvSync { sender_computer_id, sender_version_clock, items, .. } => {
            handle_env_sync(hub, &req.peer.to_string(), &sender_computer_id, sender_version_clock, items).await?
        }
        push @ WireRequest::OAuthPush { .. } => handle_oauth_push(hub, req, push).await?,
        release @ WireRequest::OAuthRelease { .. } => handle_oauth_release(hub, req, release).await?,
    };
    Ok(serde_json::to_value(resp)?)
}

#[cfg(test)]
mod tests;
