//! Per-bot same-engine multi-profile auto-rotation RPCs (`botRotationStatus`, `setBotRotation`).
//!
//! Reads and updates `kv` `rotate.<bot>` through `agent::fallback::pool` without touching SQLite schema
//! or reading vault secrets.

use super::devices::Caller;
use super::str_arg;
use crate::agent::fallback::pool::{self, RotationConfig};
use crate::hub::Hub;
use crate::store::{BotConfig, now_ms};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

fn validated_bot(hub: &Hub, body: &Value) -> Result<BotConfig> {
    let bot_id = str_arg(body, "botId")?;
    if bot_id.trim().is_empty() {
        bail!("`botId` must not be empty");
    }
    let row = hub.store.bot(bot_id)?.filter(|r| !r.deleted).ok_or_else(|| anyhow!("unknown bot"))?;
    if row.config.is_group() {
        bail!("profile rotation is not available for group chats");
    }
    if row.config.is_thread() || row.config.is_group_chat() {
        bail!("profile rotation must be configured on the owner bot, not a thread");
    }
    Ok(row.config)
}

fn status_response(hub: &Hub, cfg: &BotConfig) -> Value {
    let saved = pool::own_rotation_config(&hub.store, &cfg.id);
    let explicit = saved.is_some();
    let config = saved.unwrap_or_default();
    let available = pool::available_profiles(&hub.store, cfg);
    let steps = pool::status_summary(&hub.store, cfg, now_ms());
    json!({
        "botId": cfg.id,
        "backend": cfg.backend,
        "loginProfile": cfg.login_profile,
        "config": {
            "enabled": config.enabled,
            "profiles": config.profiles,
            "cooldownMs": config.cooldown_ms,
            "explicit": explicit,
        },
        "availableProfiles": available,
        "steps": steps,
    })
}

fn set_rotation(hub: &Hub, body: &Value) -> Result<Value> {
    let cfg = validated_bot(hub, body)?;
    let enabled = body.get("enabled").and_then(Value::as_bool).ok_or_else(|| anyhow!("`enabled` must be a boolean"))?;
    let existing = pool::own_rotation_config(&hub.store, &cfg.id);

    let cooldown_ms = match body.get("cooldownMs") {
        None | Some(Value::Null) => existing
            .as_ref()
            .map(|c| c.cooldown_ms)
            .filter(|&ms| pool::validate_cooldown_ms(ms).is_ok())
            .unwrap_or(pool::DEFAULT_COOLDOWN_MS),
        Some(value) => {
            let ms = value.as_i64().ok_or_else(|| anyhow!("`cooldownMs` must be an integer"))?;
            pool::validate_cooldown_ms(ms)?
        }
    };

    let target_agent = codync_agent::backends::agent_id(&cfg.backend);
    let profiles = match body.get("profiles") {
        None | Some(Value::Null) => {
            let same_engine_ids: HashSet<String> = crate::agent::login_profiles::all(&hub.store)
                .into_iter()
                .filter(|p| p.account.agent == target_agent)
                .map(|p| p.account.id)
                .collect();
            let mut seen = HashSet::new();
            existing
                .map(|c| c.profiles)
                .unwrap_or_default()
                .into_iter()
                .filter(|id| (id.is_empty() || same_engine_ids.contains(id)) && seen.insert(id.clone()))
                .take(pool::MAX_ROTATION_PROFILES)
                .collect()
        }
        Some(value) => {
            let arr = value.as_array().ok_or_else(|| anyhow!("`profiles` must be an array of strings"))?;
            if arr.len() > pool::MAX_ROTATION_PROFILES {
                anyhow::bail!("`profiles` accepts at most {} entries", pool::MAX_ROTATION_PROFILES);
            }
            let raw: Vec<String> =
                serde_json::from_value(value.clone()).context("`profiles` must be an array of strings")?;
            pool::validate_and_dedup_profiles(&hub.store, &cfg.backend, &raw)?
        }
    };

    let next = RotationConfig { enabled, profiles, cooldown_ms };
    pool::save_rotation_config(&hub.store, &cfg.id, &next)?;

    let _ = hub.offer_cmd(&cfg.id, crate::agent::bot::Cmd::Reconfigure(Box::new(cfg.clone())));
    hub.emit_bot(&cfg.id);

    Ok(status_response(hub, &cfg))
}

pub(super) fn call(hub: &Arc<Hub>, _caller: &Caller, method: &str, body: &Value) -> Result<Option<Value>> {
    let answer = match method {
        "botRotationStatus" => {
            let cfg = validated_bot(hub, body)?;
            status_response(hub, &cfg)
        }
        "setBotRotation" => set_rotation(hub, body)?,
        _ => return Ok(None),
    };
    Ok(Some(answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt;
    use crate::agent::bot::Cmd;
    use crate::agent::fallback::{Reason, rest};
    use crate::agent::login_profiles::{self, Kind};
    use crate::api::{dispatch, error_status};
    use crate::remote::identity::Identity;
    use crate::store::{Fallback, Scope, Store};
    use axum::http::StatusCode;
    use serde_json::json;

    struct TempDirGuard(std::path::PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_hub() -> (Arc<Hub>, TempDirGuard) {
        let dir = std::env::temp_dir().join(format!("codync-api-rotation-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = Store::open(&dir.join("host.db")).expect("store");
        *store.secret_key.locked() = Some(zeroize::Zeroizing::new(vec![6; 32]));
        let hub =
            Hub::new(store, "api-rotation-test".into(), Identity::load_or_create(&dir).expect("id"), "tok".into(), 0);
        hub.profile_sync.set_slots_dir_for_test(dir.join("login-profiles"));
        (hub, TempDirGuard(dir))
    }

    fn save_agent_bot(
        hub: &Hub,
        id: &str,
        backend: &str,
        profile: Option<&str>,
        fallbacks: Vec<Fallback>,
    ) -> BotConfig {
        let mut cfg: BotConfig =
            serde_json::from_value(json!({"id": id, "name": id, "backend": backend})).expect("bot");
        cfg.login_profile = profile.map(str::to_owned);
        cfg.fallbacks = fallbacks;
        hub.store.save_bot(&cfg).expect("save bot");
        cfg
    }

    #[tokio::test]
    async fn bot_rotation_status_default_and_set_roundtrip() {
        let (hub, _dir) = test_hub();
        login_profiles::tests::insert(&hub.store, &[("p1", "claude"), ("p2", "claude")]);
        login_profiles::note_signed_in(&hub.store, "p1", true);
        login_profiles::note_signed_in(&hub.store, "p2", true);
        let cfg = save_agent_bot(
            &hub,
            "b1",
            "claude",
            Some("p1"),
            vec![Fallback { backend: "codex".into(), ..Fallback::default() }],
        );

        let mut events = hub.events.subscribe();
        let mut cmd_rx = hub.attach_bot_for_test("b1");

        let initial =
            dispatch(&hub, &Caller::Local, "botRotationStatus", json!({"botId": "b1"})).await.expect("default status");
        assert_eq!(initial["botId"], "b1");
        assert_eq!(initial["backend"], "claude");
        assert_eq!(initial["loginProfile"], "p1");
        assert_eq!(
            initial["config"],
            json!({
                "enabled": true,
                "profiles": [],
                "cooldownMs": pool::DEFAULT_COOLDOWN_MS,
                "explicit": false,
            })
        );
        assert_eq!(initial["availableProfiles"].as_array().map(Vec::len), Some(3));
        assert_eq!(initial["steps"].as_array().map(Vec::len), Some(3));

        // Save explicit priority order (with duplicate) and custom cooldown.
        let saved = dispatch(
            &hub,
            &Caller::Local,
            "setBotRotation",
            json!({
                "botId": "b1",
                "enabled": true,
                "profiles": ["p1", "p2", "", "p1"],
                "cooldownMs": 900_000,
            }),
        )
        .await
        .expect("setBotRotation");
        assert_eq!(
            saved["config"],
            json!({
                "enabled": true,
                "profiles": ["p1", "p2", ""],
                "cooldownMs": 900_000,
                "explicit": true,
            })
        );
        let step_logins: Vec<_> = saved["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["agent"].as_str(), s["loginProfile"].as_str(), s["sameEngine"].as_bool()))
            .collect();
        assert_eq!(
            step_logins,
            [
                (Some("claude"), Some("p1"), Some(true)),
                (Some("claude"), Some("p2"), Some(true)),
                (Some("claude"), None, Some(true)),
                (Some("codex"), None, Some(false)),
            ]
        );

        // Saving emits Cmd::Reconfigure and a bot SSE event.
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::Reconfigure(_))));
        let event = events.try_recv().expect("bot event");
        assert_eq!(event["type"], "bot");
        assert_eq!(event["bot"]["id"], "b1");

        // Record a persistent usage-limit cooldown on p2 and confirm status surfaces it.
        let now = now_ms();
        rest::record(&hub.store, "claude#profile-p2", Reason::UsageLimit, now, Some(now + 120_000));
        let resting_status =
            dispatch(&hub, &Caller::Local, "botRotationStatus", json!({"botId": "b1"})).await.expect("resting status");
        let p2_step = resting_status["steps"].as_array().unwrap().iter().find(|s| s["loginProfile"] == "p2").unwrap();
        assert_eq!(p2_step["resting"], true);
        assert_eq!(p2_step["reason"], "usageLimit");
        assert_eq!(p2_step["until"], now + 120_000);
        assert_eq!(p2_step["resetsAt"], now + 120_000);

        // Disabling rotation omits `profiles` and keeps saved order/cooldown while clearing same_engine_steps.
        let disabled = dispatch(&hub, &Caller::Local, "setBotRotation", json!({"botId": "b1", "enabled": false}))
            .await
            .expect("disable rotation");
        assert_eq!(disabled["config"]["enabled"], false);
        assert_eq!(disabled["config"]["profiles"], json!(["p1", "p2", ""]));
        assert_eq!(disabled["config"]["cooldownMs"], 900_000);
        assert_eq!(disabled["config"]["explicit"], true);
        assert!(pool::same_engine_steps(&hub.store, &cfg).is_empty());
    }

    #[tokio::test]
    async fn set_bot_rotation_rejects_invalid_inputs_and_bot_kinds() {
        let (hub, _dir) = test_hub();
        login_profiles::tests::insert(&hub.store, &[("c1", "claude"), ("x1", "codex")]);
        save_agent_bot(&hub, "b1", "claude", None, Vec::new());

        let deleted_cfg = save_agent_bot(&hub, "deleted-bot", "claude", None, Vec::new());
        hub.store.delete_bot(&deleted_cfg.id).expect("delete bot");

        let group_cfg: BotConfig = serde_json::from_value(
            json!({"id": "g1", "name": "G1", "kind": "group", "members": ["b1"], "backend": "claude"}),
        )
        .expect("group");
        hub.store.save_bot(&group_cfg).expect("save group");

        let thread_cfg: BotConfig =
            serde_json::from_value(json!({"id": "t1", "name": "T1", "backend": "claude", "threadOf": "b1"}))
                .expect("thread");
        hub.store.save_bot(&thread_cfg).expect("save thread");

        for bot_id in ["missing", "deleted-bot", "g1", "t1", ""] {
            let err_status = dispatch(&hub, &Caller::Local, "botRotationStatus", json!({"botId": bot_id}))
                .await
                .expect_err("invalid botId for status");
            assert_eq!(error_status(&err_status).0, StatusCode::BAD_REQUEST, "status {bot_id}");
            let err_set = dispatch(&hub, &Caller::Local, "setBotRotation", json!({"botId": bot_id, "enabled": true}))
                .await
                .expect_err("invalid botId for set");
            assert_eq!(error_status(&err_set).0, StatusCode::BAD_REQUEST, "set {bot_id}");
        }

        for bad_body in [
            json!({"botId": "b1"}),
            json!({"botId": "b1", "enabled": "yes"}),
            json!({"botId": "b1", "enabled": true, "profiles": ["x1"]}),
            json!({"botId": "b1", "enabled": true, "profiles": ["nope"]}),
            json!({"botId": "b1", "enabled": true, "profiles": ["   "]}),
            json!({"botId": "b1", "enabled": true, "profiles": "c1"}),
            json!({"botId": "b1", "enabled": true, "profiles": vec!["c1"; pool::MAX_ROTATION_PROFILES + 1]}),
            json!({"botId": "b1", "enabled": true, "cooldownMs": -1}),
            json!({"botId": "b1", "enabled": true, "cooldownMs": pool::MIN_COOLDOWN_MS - 1}),
            json!({"botId": "b1", "enabled": true, "cooldownMs": pool::MAX_COOLDOWN_MS + 1}),
            json!({"botId": "b1", "enabled": true, "cooldownMs": 60_000.5}),
            json!({"botId": "b1", "enabled": true, "cooldownMs": "60000"}),
        ] {
            let err = dispatch(&hub, &Caller::Local, "setBotRotation", bad_body.clone())
                .await
                .expect_err("bad body rejected");
            assert_eq!(error_status(&err).0, StatusCode::BAD_REQUEST, "{bad_body}");
        }
    }

    #[tokio::test]
    async fn delegated_oauth_slot_marked_and_excluded_from_rotation() {
        let (hub, _dir) = test_hub();
        login_profiles::tests::insert(&hub.store, &[("oauth-delegated", "codex"), ("oauth-local", "codex")]);
        login_profiles::note_signed_in(&hub.store, "oauth-delegated", true);
        login_profiles::note_signed_in(&hub.store, "oauth-local", true);
        crate::agent::profile_sync::set_oauth_ownership(
            &hub,
            "oauth-delegated",
            "release",
            Some("oracle"),
            false,
            false,
        )
        .await
        .expect("delegate oauth profile");
        let cfg = save_agent_bot(&hub, "b-codex", "codex", None, Vec::new());

        // Auto-discovery mode: delegated slot appears in availableProfiles with delegated=true, usable=false,
        // and never enters same_engine_steps or steps.
        let auto_status = dispatch(&hub, &Caller::Local, "botRotationStatus", json!({"botId": "b-codex"}))
            .await
            .expect("auto status");
        let delegated_entry = auto_status["availableProfiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "oauth-delegated")
            .expect("delegated entry");
        assert_eq!(delegated_entry["delegated"], true);
        assert_eq!(delegated_entry["usable"], false);
        assert!(
            auto_status["steps"].as_array().unwrap().iter().all(|s| s["loginProfile"] != "oauth-delegated"),
            "delegated profile excluded in auto mode"
        );
        assert!(
            pool::same_engine_steps(&hub.store, &cfg)
                .iter()
                .all(|s| s.login_profile.as_deref() != Some("oauth-delegated"))
        );

        // Explicit mode: delegated slot still never enters runtime steps or same_engine_steps.
        let explicit_status = dispatch(
            &hub,
            &Caller::Local,
            "setBotRotation",
            json!({
                "botId": "b-codex",
                "enabled": true,
                "profiles": ["", "oauth-delegated", "oauth-local"],
            }),
        )
        .await
        .expect("explicit status");
        assert!(
            explicit_status["steps"].as_array().unwrap().iter().all(|s| s["loginProfile"] != "oauth-delegated"),
            "delegated profile excluded in explicit mode"
        );
        assert!(
            pool::same_engine_steps(&hub.store, &cfg)
                .iter()
                .all(|s| s.login_profile.as_deref() != Some("oauth-delegated"))
        );
    }

    #[tokio::test]
    async fn api_enforces_caller_permissions_and_never_leaks_secrets() {
        let (hub, _dir) = test_hub();
        let key_id = login_profiles::add(&hub.store, "claude", Kind::ApiKey).await.expect("add api key")["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let secret_val = "sk-secret-rotation-do-not-leak";
        let secret_var = "MY_SECRET_TOKEN_NAME";
        let vars = json!({ secret_var: secret_val });
        login_profiles::keys::set(&hub.store, &key_id, vars.as_object().unwrap(), &[]).await.expect("set keys");
        save_agent_bot(&hub, "b1", "claude", None, Vec::new());

        let control = Caller::Device { key: "dev1".into(), scopes: vec![Scope::Control] };
        let screen = Caller::Device { key: "dev2".into(), scopes: vec![Scope::Screen] };
        let empty = Caller::Device { key: "dev3".into(), scopes: vec![] };
        let pairing = Caller::Pairing { key: "pair1".into() };

        for method in ["botRotationStatus", "setBotRotation"] {
            for denied in [&screen, &empty, &pairing] {
                let err = dispatch(&hub, denied, method, json!({"botId": "b1", "enabled": true}))
                    .await
                    .expect_err("caller denied");
                assert_eq!(error_status(&err).0, StatusCode::FORBIDDEN, "{method}");
            }
        }

        let status =
            dispatch(&hub, &control, "botRotationStatus", json!({"botId": "b1"})).await.expect("control status");
        let saved = dispatch(
            &hub,
            &control,
            "setBotRotation",
            json!({"botId": "b1", "enabled": true, "profiles": ["", key_id]}),
        )
        .await
        .expect("control set");

        for payload in [status, saved] {
            let text = payload.to_string();
            assert!(!text.contains(secret_val), "secret value leaked: {text}");
            assert!(!text.contains(secret_var), "secret env var name leaked: {text}");
        }
    }
}
