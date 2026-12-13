//! Same-agent multi-profile auto-rotation (`kv` `rotate.<bot>` and usable saved login profiles).
//!
//! When a bot runs an engine that has multiple usable login profiles (either via explicit `rotate.<bot>` config
//! or automatically discovered signed-in account slots / configured API key profiles), same-engine profiles are
//! placed immediately after Step 0 and before cross-engine `fallbacks`, so quota/rate-limit failures rotate across
//! profiles of the same engine first and only degrade to cross-engine fallbacks once every profile is cooling or
//! exhausted.

use super::{Reason, rest, step_login};
use crate::agent::login_profiles;
use crate::store::{BotConfig, Fallback, Store};
use codync_agent::backends::agent_id;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

pub const DEFAULT_COOLDOWN_MS: i64 = 60 * 60 * 1000;

fn yes() -> bool {
    true
}

fn default_cooldown_ms() -> i64 {
    DEFAULT_COOLDOWN_MS
}

/// Per-bot profile rotation configuration stored under `kv` key `rotate.<bot>`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RotationConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default = "default_cooldown_ms")]
    pub cooldown_ms: i64,
}

pub fn rotation_key(bot: &str) -> String {
    format!("rotate.{bot}")
}

/// Reads `rotate.<bot>`, or for a thread whose backend matches its owner bot, falls back to `rotate.<owner>`.
pub fn rotation_config(store: &Store, cfg: &BotConfig) -> Option<RotationConfig> {
    if let Some(raw) = store.kv_get(&rotation_key(&cfg.id))
        && let Ok(parsed) = serde_json::from_str::<RotationConfig>(&raw)
    {
        return Some(parsed);
    }
    let owner = cfg.thread_of.as_deref()?;
    let owner_cfg = store.bot(owner).ok().flatten()?.config;
    if agent_id(&owner_cfg.backend) != agent_id(&cfg.backend) {
        return None;
    }
    let raw = store.kv_get(&rotation_key(owner))?;
    serde_json::from_str::<RotationConfig>(&raw).ok()
}

/// Optional bounded cooldown override (ms) configured in `rotate.<bot>` when enabled.
pub fn cooldown_ms(store: &Store, cfg: &BotConfig) -> Option<i64> {
    rotation_config(store, cfg).filter(|r| r.enabled && r.cooldown_ms > 0).map(|r| r.cooldown_ms)
}

/// Resolves the ordered same-engine fallback steps after Step 0 (`cfg` itself).
pub fn same_engine_steps(store: &Store, cfg: &BotConfig) -> Vec<Fallback> {
    let config = rotation_config(store, cfg);
    if config.as_ref().is_some_and(|c| !c.enabled) {
        return Vec::new();
    }

    let target_agent = agent_id(&cfg.backend);
    let ordered_profiles: Vec<Option<String>> = if let Some(explicit) =
        config.as_ref().filter(|c| c.enabled && !c.profiles.is_empty())
    {
        let mut unique = Vec::new();
        for entry in &explicit.profiles {
            let candidate = if entry.is_empty() {
                Some(None)
            } else if login_profiles::find(store, entry).is_ok_and(|p| {
                p.account.agent == target_agent && !crate::agent::profile_sync::is_delegated(store, entry)
            }) {
                Some(Some(entry.clone()))
            } else {
                None
            };
            if let Some(profile) = candidate
                && !unique.contains(&profile)
            {
                unique.push(profile);
            }
        }
        rotate_after(unique, &cfg.login_profile)
    } else {
        // Custom commands do not use Codync-managed login profiles unless explicitly listed above.
        if cfg.command.as_deref().is_some_and(|c| !c.trim().is_empty()) {
            return Vec::new();
        }
        let usable: Vec<Option<String>> =
            login_profiles::usable_for_backend(store, &cfg.backend).into_iter().map(|p| Some(p.account.id)).collect();
        rotate_after(usable, &cfg.login_profile)
    };

    ordered_profiles
        .into_iter()
        .filter(|profile| *profile != cfg.login_profile)
        .map(|login_profile| Fallback {
            backend: cfg.backend.clone(),
            command: cfg.command.clone(),
            login_profile,
            model: cfg.model.clone(),
            model_options: cfg.model_options.clone(),
        })
        .collect()
}

fn rotate_after(profiles: Vec<Option<String>>, current: &Option<String>) -> Vec<Option<String>> {
    let Some(pos) = profiles.iter().position(|p| p == current) else {
        return profiles;
    };
    profiles[pos + 1..].iter().chain(&profiles[..pos]).cloned().collect()
}

/// Full effective steps after Step 0 (`cfg` itself): same-engine rotation profiles first, then cross-engine `fallbacks`,
/// deduplicated by login key while preserving explicit `cfg.fallbacks` placement during auto-discovery.
pub fn chain_after_zero(store: &Store, cfg: &BotConfig) -> Vec<Fallback> {
    let zero = super::key(cfg, 0);
    let explicit_fallback_logins: HashSet<String> = cfg.fallbacks.iter().map(step_login).collect();
    let explicit_pool = rotation_config(store, cfg).is_some_and(|r| r.enabled && !r.profiles.is_empty());

    let mut seen = HashSet::from([zero]);
    let mut out = Vec::new();

    for step in same_engine_steps(store, cfg) {
        let login = step_login(&step);
        let key = super::fallback_key(&step);
        if (!explicit_pool && explicit_fallback_logins.contains(&login)) || !seen.insert(key) {
            continue;
        }
        out.push(step);
    }

    for step in &cfg.fallbacks {
        if seen.insert(super::fallback_key(step)) {
            out.push(step.clone());
        }
    }

    out
}

/// Structured per-step status summary (safe for logs/notices: no secrets, tokens, cookies, or keys).
pub fn status_summary(store: &Store, cfg: &BotConfig, now: i64) -> Vec<Value> {
    (0..super::steps_in(store, cfg))
        .map(|step| {
            let on = super::effective_in(store, cfg, step);
            let login = super::login_in(store, cfg, step);
            let label = super::named(store, &on.backend, on.login_profile.as_deref());
            let r = rest::get(store, &login, now);
            json!({
                "step": step,
                "agent": on.backend,
                "loginProfile": on.login_profile,
                "label": label,
                "sameEngine": on.backend == cfg.backend,
                "resting": r.is_some(),
                "reason": r.map(|x| x.reason),
                "until": r.map(|x| x.until),
                "resetsAt": r.filter(|x| x.reason == Reason::UsageLimit).map(|x| x.until),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt;
    use crate::agent::login_profiles::{self, Kind};
    use std::path::Path;

    fn bot_cfg(backend: &str, profile: Option<&str>, fallbacks: Vec<Fallback>) -> BotConfig {
        let mut cfg: BotConfig =
            serde_json::from_value(json!({"id": "b1", "name": "B1", "backend": backend})).expect("bot");
        cfg.login_profile = profile.map(str::to_owned);
        cfg.fallbacks = fallbacks;
        cfg
    }

    #[tokio::test]
    async fn auto_discovers_only_usable_same_engine_profiles_before_cross_engine_fallbacks() {
        let store = Store::open(Path::new(":memory:")).expect("store");
        *store.secret_key.locked() = Some(zeroize::Zeroizing::new(vec![7; 32]));
        // Signed-out account (should be skipped)
        login_profiles::tests::insert(&store, &[("signed-out", "claude")]);
        // Signed-in accounts (should be included)
        login_profiles::tests::insert(&store, &[("acct-1", "claude"), ("acct-2", "claude"), ("other", "codex")]);
        login_profiles::note_signed_in(&store, "acct-1", true);
        login_profiles::note_signed_in(&store, "acct-2", true);
        login_profiles::note_signed_in(&store, "other", true);
        // Empty API key (should be skipped) vs populated API key (should be included)
        let _empty_key = login_profiles::add(&store, "claude", Kind::ApiKey).await.unwrap();
        let ready_key = login_profiles::add(&store, "claude", Kind::ApiKey).await.unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let vars = json!({"ANTHROPIC_API_KEY": "sk-test-ready"});
        login_profiles::keys::set(&store, &ready_key, vars.as_object().unwrap(), &[])
            .await
            .unwrap();

        let cfg = bot_cfg(
            "claude",
            None,
            vec![Fallback { backend: "codex".into(), ..Fallback::default() }],
        );
        let chain = chain_after_zero(&store, &cfg);
        let labels: Vec<_> = chain.iter().map(|f| (f.backend.as_str(), f.login_profile.as_deref())).collect();
        assert_eq!(
            labels,
            [
                ("claude", Some("acct-1")),
                ("claude", Some("acct-2")),
                ("claude", Some(ready_key.as_str())),
                ("codex", None),
            ]
        );
    }

    #[test]
    fn explicit_rotate_config_respects_cyclic_order_and_disable_flag() {
        let store = Store::open(Path::new(":memory:")).expect("store");
        login_profiles::tests::insert(&store, &[("p1", "antigravity"), ("p2", "antigravity"), ("p3", "antigravity")]);
        login_profiles::note_signed_in(&store, "p1", true);
        login_profiles::note_signed_in(&store, "p2", true);
        login_profiles::note_signed_in(&store, "p3", true);

        store
            .kv_set(
                "rotate.b1",
                &json!({"enabled": true, "profiles": ["p1", "p2", "p3", ""], "cooldownMs": 30000}).to_string(),
            )
            .unwrap();
        let cfg = bot_cfg(
            "antigravity",
            Some("p2"),
            vec![Fallback { backend: "codex".into(), ..Fallback::default() }],
        );
        let chain = chain_after_zero(&store, &cfg);
        let order: Vec<_> = chain.iter().map(|f| (f.backend.as_str(), f.login_profile.as_deref())).collect();
        assert_eq!(
            order,
            [
                ("antigravity", Some("p3")),
                ("antigravity", None),
                ("antigravity", Some("p1")),
                ("codex", None),
            ]
        );
        assert_eq!(cooldown_ms(&store, &cfg), Some(30_000));

        // Explicit opt-out disables same-engine auto-rotation even when multiple signed-in profiles exist.
        store
            .kv_set("rotate.b1", &json!({"enabled": false, "profiles": ["p1", "p2"]}).to_string())
            .unwrap();
        let disabled = chain_after_zero(&store, &cfg);
        let order: Vec<_> = disabled.iter().map(|f| (f.backend.as_str(), f.login_profile.as_deref())).collect();
        assert_eq!(order, [("codex", None)]);
    }
}
