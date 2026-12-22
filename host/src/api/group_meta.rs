//! Per-group reply routing (`group_meta:<groupId>`), persisted in the existing `kv` table beside the
//! group board: who answers a message in the room and optional per-group concurrency limit. One JSON
//! value per group, stamped with a `revision` the caller may guard its save with (compare-and-set,
//! conflict answered with the current record). A missing record is the default: `auto`, no admin,
//! revision 1. Read-only `hostMaxConcurrency` and `effectiveConcurrency` hints are attached on read/save
//! responses without being persisted. No schema change.

use crate::api::{revision_arg, validated_group_id};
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
    /// Whether automatic group chatter is paused ("停聊推进") while background work continues.
    #[serde(default)]
    pub chat_paused: bool,
}

impl Default for GroupMeta {
    fn default() -> Self {
        Self {
            revision: default_revision(),
            reply_policy: ReplyPolicy::Auto,
            admin_id: String::new(),
            max_concurrency: None,
            chat_paused: false,
        }
    }
}

fn key(group_id: &str) -> String {
    format!("{KEY_PREFIX}{group_id}")
}

/// Read routing metadata without defaulting on corruption; authorization must fail closed.
pub(crate) fn record(hub: &Hub, group_id: &str) -> Result<GroupMeta> {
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

fn with_concurrency_hints(hub: &Hub, meta: &GroupMeta) -> Result<Value> {
    let mut value = serde_json::to_value(meta)?;
    value["hostMaxConcurrency"] = json!(hub.concurrency.group_hardware_cap());
    value["effectiveConcurrency"] = json!(hub.concurrency.effective_group_limit(meta.max_concurrency));
    Ok(value)
}

/// Writes `meta` under the next revision. With `expected`, the write only happens over that
/// revision; any other answer carries the current record for the caller to reload.
fn save(hub: &Hub, group_id: &str, meta: GroupMeta, chat_paused: Option<bool>, expected: Option<u64>) -> Result<Value> {
    let (response, transition) = hub.store.with_immediate(|tx| {
        let current = match crate::api::group_kanban::kv_read_tx(tx, &key(group_id))? {
            Some(text) => serde_json::from_str::<GroupMeta>(&text)?,
            None => GroupMeta::default(),
        };
        if expected.is_some_and(|revision| revision != current.revision) {
            return Ok((json!({ "conflict": true, "current": with_concurrency_hints(hub, &current)? }), None));
        }
        let next_chat_paused = chat_paused.unwrap_or(current.chat_paused);
        let next = GroupMeta { revision: current.revision + 1, chat_paused: next_chat_paused, ..meta };
        let text = serde_json::to_string(&next)?;
        if text.len() > MAX_META_BYTES {
            return Err(anyhow!("reply policy exceeds the size limit"));
        }
        crate::api::group_kanban::kv_write_tx(tx, &key(group_id), &text)?;
        Ok((json!({ "meta": with_concurrency_hints(hub, &next)? }), Some((current.chat_paused, next_chat_paused))))
    })?;
    if let Some((prev_paused, next_paused)) = transition {
        if !prev_paused && next_paused {
            crate::chat::group::pause_chatter(hub, group_id);
            let data = json!({
                "text": "⏸️ 已进入「停聊推进」：暂停群内自动续聊，后台任务将继续完成。",
                "style": crate::agent::bot::NoticeStyle::Info,
            });
            hub.add_entry(
                &crate::store::Lane::main(group_id),
                crate::store::EntryKind::Notice,
                hub.store.max_turn(group_id),
                &data,
            );
        } else if prev_paused && !next_paused {
            crate::chat::group::resume_chatter(hub, group_id);
        }
    }
    Ok(response)
}

pub fn call(hub: &Hub, method: &str, body: &Value) -> Result<Option<Value>> {
    match method {
        "groupMetaGet" => {
            let group_id = validated_group_id(hub, body)?;
            let meta = record(hub, &group_id)?;
            let avatar_image = crate::icons::get_data_url(&hub.store, &format!("bot:{group_id}"))?;
            Ok(Some(json!({ "meta": with_concurrency_hints(hub, &meta)?, "avatarImage": avatar_image })))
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
            let chat_paused = match body.get("chatPaused") {
                None => None,
                Some(value) => Some(value.as_bool().ok_or_else(|| anyhow!("`chatPaused` must be a boolean"))?),
            };
            let meta = GroupMeta {
                revision: default_revision(),
                reply_policy,
                admin_id,
                max_concurrency,
                chat_paused: chat_paused.unwrap_or(false),
            };
            Ok(Some(save(hub, &group_id, meta, chat_paused, revision_arg(body)?)?))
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
    #[test]
    fn chat_paused_toggles_posts_notice_and_stays_preserved_when_omitted() {
        let hub = fixture();
        assert_eq!(get(&hub)["meta"]["chatPaused"], false);

        let paused = save(&hub, json!({"groupId": "g1", "revision": 1, "chatPaused": true}));
        assert_eq!(paused["meta"]["chatPaused"], true);
        assert!(stored(&hub, "g1").chat_paused);
        let entries: Vec<_> =
            hub.store.entries_since(0, 100).unwrap().into_iter().filter(|e| e.bot_id == "g1").collect();
        assert!(
            entries.iter().any(|e| {
                e.kind == crate::store::EntryKind::Notice.as_str()
                    && e.data["text"].as_str().is_some_and(|t| t.contains("停聊推进"))
            }),
            "false -> true transition should append an info notice"
        );

        // Saving replyPolicy/maxConcurrency without chatPaused must not overwrite chatPaused: true.
        let preserved = save(
            &hub,
            json!({"groupId": "g1", "revision": 2, "replyPolicy": "mention", "adminId": "", "maxConcurrency": 2}),
        );
        assert_eq!(preserved["meta"]["chatPaused"], true);
        assert_eq!(preserved["meta"]["replyPolicy"], "mention");
        assert!(stored(&hub, "g1").chat_paused);

        let resumed = save(&hub, json!({"groupId": "g1", "revision": 3, "chatPaused": false}));
        assert_eq!(resumed["meta"]["chatPaused"], false);
        assert!(!stored(&hub, "g1").chat_paused);
    }

    #[test]
    fn non_boolean_chat_paused_is_rejected_without_writing() {
        let hub = fixture();
        for bad in [json!(null), json!("true"), json!(1)] {
            assert!(
                call(&hub, "groupMetaSave", &json!({"groupId": "g1", "chatPaused": bad})).is_err(),
                "expected error for chatPaused={bad}"
            );
        }
        assert_eq!(hub.store.kv_prefix(KEY_PREFIX), [] as [String; 0]);
    }

    #[tokio::test]
    async fn group_meta_get_reports_custom_avatar_image_read_only() {
        let hub = fixture();
        assert!(get(&hub)["avatarImage"].is_null());

        let mut png = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::new_rgba8(4, 4).write_to(&mut png, ::image::ImageFormat::Png).unwrap();
        crate::icons::apply_avatar_change(&hub, "bot:g1", crate::icons::AvatarChange::Set { png: png.into_inner() })
            .await
            .unwrap();

        let meta = get(&hub);
        assert!(meta["avatarImage"].as_str().unwrap().starts_with("data:image/png;base64,"));
        save(&hub, json!({"groupId": "g1", "replyPolicy": "mention", "adminId": ""}));
        let persisted = hub.store.kv_read(&key("g1")).unwrap().unwrap();
        assert!(!persisted.contains("avatarImage"));
    }

    #[test]
    fn group_meta_get_reports_auto_16_and_honors_manual_and_env_caps() {
        use crate::LockExt;
        let env_lock = crate::concurrency::TEST_ENV_LOCK.locked();
        let _g1 = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GLOBAL_MAX, None);
        let _g2 = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GROUP_MAX, None);

        let hub = fixture();
        hub.concurrency.set_honor_env_overrides(true);

        let initial = get(&hub);
        assert!(initial["meta"].get("maxConcurrency").is_none());
        assert_eq!(initial["meta"]["hostMaxConcurrency"], 16);
        assert_eq!(initial["meta"]["effectiveConcurrency"], 16);
        assert_eq!(crate::chat::group::effective_limit(&hub, "g1"), 16);

        let rev1 = initial["meta"]["revision"].as_u64().expect("revision");
        save(
            &hub,
            json!({"groupId": "g1", "revision": rev1, "replyPolicy": "auto", "adminId": "", "maxConcurrency": 4}),
        );
        let after4 = get(&hub);
        assert_eq!(after4["meta"]["maxConcurrency"], 4);
        assert_eq!(after4["meta"]["hostMaxConcurrency"], 16);
        assert_eq!(after4["meta"]["effectiveConcurrency"], 4);
        assert_eq!(crate::chat::group::effective_limit(&hub, "g1"), 4);

        let rev2 = after4["meta"]["revision"].as_u64().expect("revision");
        save(
            &hub,
            json!({"groupId": "g1", "revision": rev2, "replyPolicy": "auto", "adminId": "", "maxConcurrency": 16}),
        );
        let after16 = get(&hub);
        assert_eq!(after16["meta"]["maxConcurrency"], 16);
        assert_eq!(after16["meta"]["effectiveConcurrency"], 16);

        let _group_env = crate::concurrency::EnvGuard::set(&env_lock, crate::concurrency::ENV_GROUP_MAX, Some("3"));
        let capped = get(&hub);
        assert_eq!(capped["meta"]["hostMaxConcurrency"], 3);
        assert_eq!(capped["meta"]["effectiveConcurrency"], 3);
        assert_eq!(crate::chat::group::effective_limit(&hub, "g1"), 3);

        let rev3 = capped["meta"]["revision"].as_u64().expect("revision");
        save(
            &hub,
            json!({"groupId": "g1", "revision": rev3, "replyPolicy": "auto", "adminId": "", "maxConcurrency": 2}),
        );
        let lower = get(&hub);
        assert_eq!(lower["meta"]["hostMaxConcurrency"], 3);
        assert_eq!(lower["meta"]["effectiveConcurrency"], 2);
        assert_eq!(crate::chat::group::effective_limit(&hub, "g1"), 2);
    }
}
