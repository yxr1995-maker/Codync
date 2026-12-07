//! Per-group reply routing (`group_meta:<groupId>`), persisted in the existing `kv` table beside the
//! group board: who answers a message in the room and optional per-group concurrency limit. One JSON
//! value per group, stamped with a `revision` the caller may guard its save with (compare-and-set,
//! conflict answered with the current record). A missing record is the default: `auto`, no admin,
//! revision 1. Read-only `hostMaxConcurrency` and `effectiveConcurrency` hints are attached on read/save
//! responses without being persisted. No schema change.

use crate::api::{revision_arg, validated_group_id};
use crate::chat::group::concurrency_public::{effective_concurrency_for, host_concurrency_cap};
use crate::hub::Hub;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const KEY_PREFIX: &str = "group_meta:";
const MAX_META_BYTES: usize = 4 * 1024;
const MAX_ID_CHARS: usize = 64;

/// Who answers a message the group's room turn takes: everyone eligible (the default), the admin
/// alone (or whoever the message names), or only the members the message names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplyPolicy {
    #[default]
    Auto,
    Admin,
    Mention,
}

fn default_revision() -> u64 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMeta {
    /// Bumped on every save; a caller that names it writes only over that revision.
    #[serde(default = "default_revision")]
    pub revision: u64,
    #[serde(default)]
    pub reply_policy: ReplyPolicy,
    /// The member the `admin` policy asks first; empty while none is chosen.
    #[serde(default)]
    pub admin_id: String,
    /// Optional per-group concurrency limit (`None` lets the host choose from hardware + pressure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u8>,
}

impl Default for GroupMeta {
    fn default() -> Self {
        Self {
            revision: default_revision(),
            reply_policy: ReplyPolicy::Auto,
            admin_id: String::new(),
            max_concurrency: None,
        }
    }
}

fn key(group_id: &str) -> String {
    format!("{KEY_PREFIX}{group_id}")
}

fn record(hub: &Hub, group_id: &str) -> Result<GroupMeta> {
    match hub.store.kv_read(&key(group_id))? {
        Some(text) => Ok(serde_json::from_str(&text)?),
        None => Ok(GroupMeta::default()),
    }
}

/// The group's routing for its room turns. A missing or unreadable record is the default (`auto`):
/// a group turn must not fail because a preference row doesn't read.
pub(crate) fn stored(hub: &Hub, group_id: &str) -> GroupMeta {
    hub.store
        .kv_read(&key(group_id))
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn with_concurrency_hints(meta: &GroupMeta) -> Result<Value> {
    let mut value = serde_json::to_value(meta)?;
    value["hostMaxConcurrency"] = json!(host_concurrency_cap());
    value["effectiveConcurrency"] = json!(effective_concurrency_for(meta.max_concurrency));
    Ok(value)
}

/// Writes `meta` under the next revision. With `expected`, the write only happens over that
/// revision; any other answer carries the current record for the caller to reload.
fn save(hub: &Hub, group_id: &str, meta: GroupMeta, expected: Option<u64>) -> Result<Value> {
    hub.store.with_immediate(|tx| {
        let current = match crate::api::group_kanban::kv_read_tx(tx, &key(group_id))? {
            Some(text) => serde_json::from_str::<GroupMeta>(&text)?,
            None => GroupMeta::default(),
        };
        if expected.is_some_and(|revision| revision != current.revision) {
            return Ok(json!({ "conflict": true, "current": with_concurrency_hints(&current)? }));
        }
        let next = GroupMeta { revision: current.revision + 1, ..meta };
        let text = serde_json::to_string(&next)?;
        if text.len() > MAX_META_BYTES {
            return Err(anyhow!("reply policy exceeds the size limit"));
        }
        crate::api::group_kanban::kv_write_tx(tx, &key(group_id), &text)?;
        Ok(json!({ "meta": with_concurrency_hints(&next)? }))
    })
}

pub fn call(hub: &Hub, method: &str, body: &Value) -> Result<Option<Value>> {
    match method {
        "groupMetaGet" => {
            let group_id = validated_group_id(hub, body)?;
            let meta = record(hub, &group_id)?;
            Ok(Some(json!({ "meta": with_concurrency_hints(&meta)? })))
        }
        "groupMetaSave" => {
            let group_id = validated_group_id(hub, body)?;
            let reply_policy: ReplyPolicy = match body.get("replyPolicy") {
                None => ReplyPolicy::Auto,
                Some(value) => serde_json::from_value(value.clone()).map_err(|_| anyhow!("invalid `replyPolicy`"))?,
            };
            let admin_id = match body.get("adminId") {
                None => String::new(),
                Some(value) => value.as_str().ok_or_else(|| anyhow!("`adminId` must be a string"))?.to_owned(),
            };
            if admin_id.len() > MAX_ID_CHARS {
                return Err(anyhow!("`adminId` is too long"));
            }
            if !admin_id.is_empty() {
                let group = hub.store.bot(&group_id)?.ok_or_else(|| anyhow!("group not found"))?;
                if !group.config.members.contains(&admin_id) {
                    return Err(anyhow!("admin is not a member of this group"));
                }
            }
            let max_concurrency = match body.get("maxConcurrency") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .and_then(|n| u8::try_from(n).ok())
                        .filter(|&n| n >= 1)
                        .ok_or_else(|| anyhow!("invalid `maxConcurrency`"))?,
                ),
            };
            let meta = GroupMeta { revision: default_revision(), reply_policy, admin_id, max_concurrency };
            Ok(Some(save(hub, &group_id, meta, revision_arg(body)?)?))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Hub;
    use crate::remote::identity::Identity;
    use crate::store::{BotConfig, Store};
    use serde_json::json;

    fn group(id: &str) -> BotConfig {
        serde_json::from_value(json!({
            "id": id, "name": id, "kind": "group", "members": ["a1", "a1@laptop"], "backend": "claude"
        }))
        .expect("a group")
    }

    fn fixture() -> std::sync::Arc<Hub> {
        let dir = std::env::temp_dir().join(format!("codync-group-meta-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let hub = Hub::new(
            Store::open(&dir.join("t.db")).expect("a store"),
            "meta-test".into(),
            Identity::load_or_create(&dir).expect("an identity"),
            "test".into(),
            0,
        );
        hub.store.save_bot(&group("g1")).unwrap();
        hub
    }

    fn get(hub: &Hub) -> Value {
        call(hub, "groupMetaGet", &json!({"groupId": "g1"})).unwrap().unwrap()
    }

    fn save(hub: &Hub, body: Value) -> Value {
        call(hub, "groupMetaSave", &body).unwrap().unwrap()
    }

    #[test]
    fn a_missing_record_is_auto_with_revision_one() {
        let hub = fixture();
        let meta = get(&hub);
        assert_eq!(meta["meta"]["revision"], 1);
        assert_eq!(meta["meta"]["replyPolicy"], "auto");
        assert_eq!(meta["meta"]["adminId"], "");
        assert!(meta["meta"].get("maxConcurrency").is_none());
        assert!(meta["meta"]["hostMaxConcurrency"].as_u64().unwrap() >= 1);
        assert!(meta["meta"]["effectiveConcurrency"].as_u64().unwrap() >= 1);
        assert_eq!(stored(&hub, "g1"), GroupMeta::default());
        assert!(hub.store.kv_read(&key("g1")).unwrap().is_none(), "read-only get writes nothing");
    }

    #[test]
    fn a_policy_and_its_admin_round_trip() {
        let hub = fixture();
        save(&hub, json!({"groupId": "g1", "replyPolicy": "admin", "adminId": "a1@laptop", "maxConcurrency": 2}));
        let meta = get(&hub);
        assert_eq!(meta["meta"]["replyPolicy"], "admin");
        assert_eq!(meta["meta"]["adminId"], "a1@laptop");
        assert_eq!(meta["meta"]["maxConcurrency"], 2);
        assert_eq!(meta["meta"]["revision"], 2);
        assert!(meta["meta"]["hostMaxConcurrency"].as_u64().unwrap() >= 1);
        assert!(meta["meta"]["effectiveConcurrency"].as_u64().unwrap() >= 1);
        assert_eq!(stored(&hub, "g1").reply_policy, ReplyPolicy::Admin);
        assert_eq!(stored(&hub, "g1").max_concurrency, Some(2));
        let persisted = hub.store.kv_read(&key("g1")).unwrap().unwrap();
        assert!(!persisted.contains("hostMaxConcurrency"));
        assert!(!persisted.contains("effectiveConcurrency"));
    }

    #[test]
    fn a_stale_revision_conflicts_and_returns_the_current_record() {
        let hub = fixture();
        save(&hub, json!({"groupId": "g1", "revision": 1, "replyPolicy": "mention", "adminId": ""}));
        let conflict = save(&hub, json!({"groupId": "g1", "revision": 1, "replyPolicy": "auto", "adminId": ""}));
        assert_eq!(conflict["conflict"], true);
        assert_eq!(conflict["current"]["replyPolicy"], "mention");
        assert_eq!(conflict["current"]["revision"], 2);
        assert_eq!(get(&hub)["meta"]["replyPolicy"], "mention", "the conflicting save wrote nothing");
    }

    #[test]
    fn a_save_without_a_revision_stays_the_plain_overwrite() {
        let hub = fixture();
        save(&hub, json!({"groupId": "g1", "replyPolicy": "admin", "adminId": "a1"}));
        let saved = save(&hub, json!({"groupId": "g1", "replyPolicy": "mention", "adminId": ""}));
        assert_eq!(saved["meta"]["revision"], 3);
        assert_eq!(get(&hub)["meta"]["replyPolicy"], "mention");
    }

    #[test]
    fn invalid_policies_admins_and_groups_are_rejected_without_writing() {
        let hub = fixture();
        for body in [
            json!({"groupId": "g1", "replyPolicy": "everyone"}),
            json!({"groupId": "g1", "replyPolicy": "admin", "adminId": "outsider"}),
            json!({"groupId": "g1", "replyPolicy": "admin", "adminId": 7}),
            json!({"groupId": "g1", "maxConcurrency": 0}),
            json!({"groupId": "g1", "maxConcurrency": "two"}),
            json!({"groupId": "missing", "replyPolicy": "auto"}),
            json!({"groupId": "../g1", "replyPolicy": "auto"}),
        ] {
            assert!(call(&hub, "groupMetaSave", &body).is_err(), "{body}");
        }
        assert_eq!(hub.store.kv_prefix(KEY_PREFIX), [] as [String; 0]);
    }

    #[test]
    fn an_unreadable_record_reads_as_the_default_for_a_group_turn() {
        let hub = fixture();
        hub.store.kv_set(&key("g1"), "{not json").unwrap();
        assert_eq!(stored(&hub, "g1"), GroupMeta::default());
    }
}
