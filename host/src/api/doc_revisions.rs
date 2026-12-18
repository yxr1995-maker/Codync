//! Host-managed document revision baselines stored in SQLite KV (`docrev.v1:...`) without polluting project workspaces.

use crate::plugins::BridgeError;
use crate::remote::crypto;
use crate::store::{Store, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;

const DOC_REV_PREFIX: &str = "docrev.v1:";
const DOC_ROLE_PREFIX: &str = "docrole.v1:";
const MAX_REVISIONS_PER_FILE: usize = 20;
const MAX_SNAPSHOT_BYTES: usize = 256 * 1024;
const MAX_DOC_REV_TOTAL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DocRevisionEntry {
    pub id: String,
    pub bot_id: String,
    pub relative_path: String,
    pub label: String,
    pub source: String,
    pub created_at: i64,
    pub sha256: String,
    pub text: String,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocRevisionSummary {
    pub id: String,
    pub label: String,
    pub source: String,
    pub created_at: i64,
    pub sha256: String,
    pub bytes: usize,
    pub pinned: bool,
}

impl From<&DocRevisionEntry> for DocRevisionSummary {
    fn from(entry: &DocRevisionEntry) -> Self {
        Self {
            id: entry.id.clone(),
            label: entry.label.clone(),
            source: entry.source.clone(),
            created_at: entry.created_at,
            sha256: entry.sha256.clone(),
            bytes: entry.text.len(),
            pinned: entry.pinned,
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = crypto::sha256(&[bytes]);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn shard_key(bot_id: &str, relative_path: &str) -> String {
    let key_hash = sha256_hex(format!("{bot_id}\0{relative_path}").as_bytes());
    format!("{DOC_REV_PREFIX}{bot_id}:{}", &key_hash[..24])
}

fn read_shard(store: &Store, key: &str) -> Result<Vec<DocRevisionEntry>, BridgeError> {
    let Some(raw) = store.kv_read(key).map_err(BridgeError::Internal)? else {
        return Ok(Vec::new());
    };
    serde_json::from_str::<Vec<DocRevisionEntry>>(&raw)
        .map_err(|e| BridgeError::Internal(anyhow::anyhow!("corrupt revision shard `{key}`: {e}")))
}

fn write_shard(store: &Store, key: &str, entries: &[DocRevisionEntry]) -> Result<(), BridgeError> {
    let serialized = serde_json::to_string(entries).map_err(|e| BridgeError::Internal(e.into()))?;
    let mut total = serialized.len();
    for existing_key in store.kv_prefix(DOC_REV_PREFIX) {
        if existing_key == key {
            continue;
        }
        if let Ok(Some(val)) = store.kv_read(&existing_key) {
            total = total.saturating_add(val.len());
        }
    }
    if total > MAX_DOC_REV_TOTAL_BYTES {
        return Err(BridgeError::PayloadTooLarge("document revision store exceeds 16 MB quota".into()));
    }
    store.kv_set(key, &serialized).map_err(BridgeError::Internal)
}

fn clipped_snapshot(text: &str) -> String {
    if text.len() <= MAX_SNAPSHOT_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_SNAPSHOT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

pub fn record_revision(
    store: &Store,
    bot_id: &str,
    relative_path: &str,
    label: &str,
    text: &str,
    source: &str,
    pinned: bool,
) -> Result<DocRevisionEntry, BridgeError> {
    let key = shard_key(bot_id, relative_path);
    let mut entries = read_shard(store, &key)?;
    let snapshot = clipped_snapshot(text);
    let hash = sha256_hex(snapshot.as_bytes());

    if let Some(last) = entries.last()
        && last.sha256 == hash
        && (!pinned || last.pinned)
    {
        return Ok(last.clone());
    }

    let entry = DocRevisionEntry {
        id: uuid::Uuid::new_v4().to_string(),
        bot_id: bot_id.to_owned(),
        relative_path: relative_path.to_owned(),
        label: label.trim().to_owned(),
        source: source.to_owned(),
        created_at: now_ms(),
        sha256: hash,
        text: snapshot,
        pinned,
    };
    entries.push(entry.clone());

    while entries.len() > MAX_REVISIONS_PER_FILE {
        if let Some(drop_idx) = entries.iter().position(|item| !item.pinned) {
            entries.remove(drop_idx);
        } else {
            entries.remove(0);
        }
    }

    write_shard(store, &key, &entries)?;
    Ok(entry)
}

pub fn ensure_initial_baseline(
    store: &Store,
    bot_id: &str,
    relative_path: &str,
    text: &str,
) -> Result<(), BridgeError> {
    let key = shard_key(bot_id, relative_path);
    let entries = read_shard(store, &key)?;
    if entries.is_empty() {
        let _ = record_revision(store, bot_id, relative_path, "Initial baseline", text, "auto-open", true)?;
    }
    Ok(())
}

pub fn list_revisions(store: &Store, bot_id: &str, relative_path: &str) -> Result<Vec<DocRevisionEntry>, BridgeError> {
    let key = shard_key(bot_id, relative_path);
    let mut entries = read_shard(store, &key)?;
    entries.reverse();
    Ok(entries)
}

pub fn get_revision(
    store: &Store,
    bot_id: &str,
    relative_path: &str,
    revision_id: &str,
) -> Result<DocRevisionEntry, BridgeError> {
    let key = shard_key(bot_id, relative_path);
    let entries = read_shard(store, &key)?;
    entries
        .into_iter()
        .find(|e| e.id == revision_id)
        .ok_or_else(|| BridgeError::NotFound(format!("unknown revision `{revision_id}`")))
}

fn role_key(bot_id: &str) -> String {
    format!("{DOC_ROLE_PREFIX}{bot_id}")
}

/// Files placed under `templates/` are always treated as locked templates by directory convention.
pub fn is_template_path(parts: &[String]) -> bool {
    parts.first().is_some_and(|seg| seg.eq_ignore_ascii_case("templates"))
}

pub fn get_doc_roles(store: &Store, bot_id: &str) -> Result<HashMap<String, String>, BridgeError> {
    let key = role_key(bot_id);
    let Some(raw) = store.kv_read(&key).map_err(BridgeError::Internal)? else {
        return Ok(HashMap::new());
    };
    let parsed: HashMap<String, String> = serde_json::from_str(&raw)
        .map_err(|e| BridgeError::Internal(anyhow::anyhow!("corrupt role map `{key}`: {e}")))?;
    Ok(parsed.into_iter().filter(|(_, role)| matches!(role.as_str(), "draft" | "reference" | "template")).collect())
}

pub fn set_doc_role(
    store: &Store,
    bot_id: &str,
    relative_path: &str,
    role: Option<&str>,
) -> Result<HashMap<String, String>, BridgeError> {
    let mut roles = get_doc_roles(store, bot_id)?;
    match role {
        None => {
            roles.remove(relative_path);
        }
        Some(role_str @ ("draft" | "reference" | "template")) => {
            if role_str == "draft" {
                roles.retain(|path, existing| path == relative_path || existing != "draft");
            }
            roles.insert(relative_path.to_owned(), role_str.to_owned());
        }
        Some(other) => {
            return Err(BridgeError::BadRequest(format!("invalid document role `{other}`")));
        }
    }
    let serialized = serde_json::to_string(&roles).map_err(|e| BridgeError::Internal(e.into()))?;
    store.kv_set(&role_key(bot_id), &serialized).map_err(BridgeError::Internal)?;
    Ok(roles)
}

pub fn is_locked_template(
    store: &Store,
    bot_id: &str,
    parts: &[String],
    relative_path: &str,
) -> Result<bool, BridgeError> {
    if is_template_path(parts) {
        return Ok(true);
    }
    let roles = get_doc_roles(store, bot_id)?;
    Ok(roles.get(relative_path).is_some_and(|r| r == "template"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_doc_roles_enforcing_single_draft_and_template_locks() {
        let dir = std::env::temp_dir().join(format!("codync-docrole-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();

        set_doc_role(&store, "b1", "a.md", Some("draft")).unwrap();
        let roles = set_doc_role(&store, "b1", "b.md", Some("draft")).unwrap();
        assert_eq!(roles.get("a.md"), None);
        assert_eq!(roles.get("b.md").map(String::as_str), Some("draft"));

        set_doc_role(&store, "b1", "contracts/base.docx", Some("template")).unwrap();
        assert!(
            is_locked_template(&store, "b1", &["contracts".into(), "base.docx".into()], "contracts/base.docx").unwrap()
        );
        assert!(
            is_locked_template(&store, "b1", &["templates".into(), "any.docx".into()], "templates/any.docx").unwrap()
        );
        assert!(!is_locked_template(&store, "b1", &["b.md".into()], "b.md").unwrap());

        set_doc_role(&store, "b1", "contracts/base.docx", None).unwrap();
        assert!(
            !is_locked_template(&store, "b1", &["contracts".into(), "base.docx".into()], "contracts/base.docx")
                .unwrap()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_deduplicates_and_evicts_unpinned_revisions() {
        let dir = std::env::temp_dir().join(format!("codync-docrev-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("test.db")).unwrap();

        ensure_initial_baseline(&store, "b1", "draft.md", "v0").unwrap();
        // Duplicate baseline does not add a second entry.
        let dup = record_revision(&store, "b1", "draft.md", "Again", "v0", "manual", false).unwrap();
        assert_eq!(list_revisions(&store, "b1", "draft.md").unwrap().len(), 1);
        assert_eq!(dup.text, "v0");

        for i in 1..=25 {
            record_revision(&store, "b1", "draft.md", &format!("v{i}"), &format!("body {i}"), "edit", false).unwrap();
        }
        let listed = list_revisions(&store, "b1", "draft.md").unwrap();
        assert_eq!(listed.len(), MAX_REVISIONS_PER_FILE);
        assert!(listed.iter().any(|e| e.pinned && e.text == "v0"), "pinned initial baseline kept");
        assert_eq!(listed[0].text, "body 25", "newest revision first");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
