//! Opt-in rotation between login profiles an agent already has.
//!
//! Nothing here signs in, creates an account, or touches a provider: it only leases one of the
//! profiles the user saved, and only when the bot's `rotate.<bot>` kv says it is on.

use crate::LockExt;
use crate::agent::fallback::pool::{RotationConfig as Config, rotation_key};
use crate::agent::fallback::{login as fallback_login, rest};
use crate::hub::Hub;
use crate::store::{BotConfig, Store, now_ms};
use crate::usage;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Disabled,
    Idle,
    Leased,
    Cooling,
}

#[derive(Clone, Debug)]
pub struct Lease {
    pub holder: String,
    pub until: Instant,
    cooldown: Duration,
}

#[derive(Default)]
pub struct State {
    leases: HashMap<(String, String), Lease>,
    cooled: HashMap<(String, String), Instant>,
}

type Key = (String, String);

fn config(store: &Store, bot: &str) -> Option<Config> {
    let config: Config = serde_json::from_str(&store.kv_get(&rotation_key(bot))?).ok()?;
    (config.enabled && !config.profiles.is_empty()).then_some(config)
}

fn cooldown(config: &Config) -> Duration {
    Duration::from_millis(u64::try_from(config.cooldown_ms.max(0)).unwrap_or(0))
}

fn key_of(backend: &str, profile: &str) -> Key {
    (backend.to_owned(), profile.to_owned())
}

fn phase(state: &State, backend: &str, profile: &str, now: Instant, disabled: bool) -> Phase {
    let key = key_of(backend, profile);
    if disabled {
        Phase::Disabled
    } else if state.leases.get(&key).is_some_and(|lease| lease.until > now) {
        Phase::Leased
    } else if state.cooled.get(&key).is_some_and(|until| *until > now) {
        Phase::Cooling
    } else {
        Phase::Idle
    }
}

fn saved(store: &Store, backend: &str, profile: &str) -> bool {
    if profile.is_empty() {
        return true;
    }
    let agent = codync_agent::backends::agent_id(backend);
    crate::agent::login_profiles::find(store, profile)
        .is_ok_and(|saved| saved.account.agent == agent && !crate::agent::profile_sync::is_delegated(store, profile))
}

/// The first profile of `bot` this thread may use. `None` leaves the bot's own setup alone.
pub fn pick(hub: &Hub, bot: &BotConfig, thread: &str, now: Instant) -> Option<String> {
    let config = config(&hub.store, &bot.id)?;
    let cooldown = cooldown(&config);
    let backend = bot.backend.clone();
    let mut state = hub.work.rotate.locked();
    let mut seen = std::collections::HashSet::new();
    for profile in config.profiles {
        if !seen.insert(profile.clone()) || !saved(&hub.store, &backend, &profile) {
            continue;
        }
        if phase(&state, &backend, &profile, now, false) != Phase::Idle {
            continue;
        }
        let mut on = bot.clone();
        on.login_profile = Some(profile.clone()).filter(|profile| !profile.is_empty());
        let login_key = fallback_login::of(&on);
        if rest::get(&hub.store, &login_key, now_ms()).is_some() || usage::spent(hub, &on).is_some() {
            state.cooled.insert(key_of(&backend, &profile), now + cooldown);
            continue;
        }
        let key = key_of(&backend, &profile);
        state.cooled.remove(&key);
        state.leases.insert(key, Lease { holder: thread.to_owned(), until: now + cooldown, cooldown });
        return Some(profile);
    }
    None
}

/// Frees the lease a thread held, so another thread can take the profile.
pub fn release(hub: &Hub, thread: &str) {
    let mut state = hub.work.rotate.locked();
    let done: Vec<Key> =
        state.leases.iter().filter(|(_, lease)| lease.holder == thread).map(|(key, _)| key.clone()).collect();
    for key in done {
        if let Some(lease) = state.leases.remove(&key) {
            state.cooled.insert(key, Instant::now() + lease.cooldown);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::login_profiles::Kind;
    use crate::chat::calls::context::tests::{bot, hub};
    use serde_json::json;

    async fn configured(hub: &Hub) -> (BotConfig, String, String) {
        let one = crate::agent::login_profiles::add(&hub.store, "claude", Kind::ApiKey).await.unwrap();
        let two = crate::agent::login_profiles::add(&hub.store, "claude", Kind::ApiKey).await.unwrap();
        let one = one["id"].as_str().unwrap().to_owned();
        let two = two["id"].as_str().unwrap().to_owned();
        hub.store
            .kv_set(
                "rotate.b",
                &json!({"enabled": true, "profiles": ["ghost", "", one, two], "cooldownMs": 60000}).to_string(),
            )
            .unwrap();
        (bot("b", "Bot", "/tmp"), one, two)
    }

    #[test]
    fn disabled_pick_is_none() {
        let hub = hub();
        assert_eq!(pick(&hub, &bot("b", "Bot", "/tmp"), "t1", Instant::now()), None);
    }

    #[tokio::test]
    async fn two_threads_do_not_share_a_profile() {
        let hub = hub();
        let (cfg, _, _) = configured(&hub).await;
        let now = Instant::now();
        let first = pick(&hub, &cfg, "t1", now).unwrap();
        let second = pick(&hub, &cfg, "t2", now).unwrap();
        assert_ne!(first, second);
        let third = pick(&hub, &cfg, "t3", now).unwrap();
        assert_ne!(third, first);
        assert_ne!(third, second);
        assert_eq!(pick(&hub, &cfg, "t4", now), None);
        release(&hub, "t1");
        assert_eq!(phase(&hub.work.rotate.locked(), "claude", &first, now, false), Phase::Cooling);
        assert_eq!(pick(&hub, &cfg, "t4", now + Duration::from_mins(2)).unwrap_or_default(), first);
    }

    #[tokio::test]
    async fn lease_cooldown_and_release_on_finish_stop_reclaim() {
        let hub = hub();
        let (cfg, one, _) = configured(&hub).await;
        hub.store
            .kv_set("rotate.b", &json!({"enabled": true, "profiles": ["", one], "cooldownMs": 60000}).to_string())
            .unwrap();
        let now = Instant::now();
        let first = pick(&hub, &cfg, "t1", now).unwrap();
        assert!(pick(&hub, &cfg, "t2", now).unwrap() != first, "a second thread gets another profile");
        release(&hub, "t1");
        assert_eq!(phase(&hub.work.rotate.locked(), "claude", &first, now, false), Phase::Cooling);
        assert!(pick(&hub, &cfg, "t3", now).is_none(), "the released profile cools down");
        hub.store.kv_delete("rotate.b").unwrap();
        assert_eq!(pick(&hub, &cfg, "t4", now + Duration::from_mins(2)), None, "unconfigured rotation is a no-op");
    }

    #[tokio::test]
    async fn pick_skips_profiles_in_persistent_rest_cooldown() {
        let hub = hub();
        let (cfg, one, two) = configured(&hub).await;
        hub.store
            .kv_set("rotate.b", &json!({"enabled": true, "profiles": [one, two], "cooldownMs": 60000}).to_string())
            .unwrap();
        let one_login = fallback_login::key("claude", None, Some(&one));
        rest::record(&hub.store, &one_login, crate::agent::fallback::Reason::UsageLimit, now_ms(), None);
        let picked = pick(&hub, &cfg, "t1", Instant::now());
        assert_eq!(picked.as_deref(), Some(two.as_str()), "resting profile is skipped");
    }

    #[tokio::test]
    async fn pick_skips_delegated_oauth_profiles() {
        let hub = hub();
        crate::agent::login_profiles::tests::insert(&hub.store, &[("deadbeef-01", "codex"), ("deadbeef-02", "codex")]);
        crate::agent::profile_sync::set_oauth_ownership(&hub, "deadbeef-01", "release", Some("oracle"), false, false)
            .await
            .expect("release oauth profile");
        hub.store
            .kv_set(
                "rotate.b",
                &json!({"enabled": true, "profiles": ["deadbeef-01", "deadbeef-02"], "cooldownMs": 60000}).to_string(),
            )
            .unwrap();
        let cfg = bot("b", "Bot", "/tmp");
        let cfg = BotConfig { backend: "codex".into(), ..cfg };
        let now = Instant::now();

        assert_eq!(pick(&hub, &cfg, "t1", now).as_deref(), Some("deadbeef-02"));
        assert_eq!(pick(&hub, &cfg, "t2", now), None, "delegated OAuth profile must never be leased");

        crate::agent::profile_sync::set_oauth_ownership(&hub, "deadbeef-01", "reclaim", None, true, false)
            .await
            .expect("reclaim oauth profile");
        assert_eq!(pick(&hub, &cfg, "t3", now).as_deref(), Some("deadbeef-01"));
    }
}
