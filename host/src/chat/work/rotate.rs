//! Opt-in rotation between login profiles an agent already has.
//!
//! Nothing here signs in, creates an account, or touches a provider: it only leases one of the
//! profiles the user saved, and only when the bot's `rotate.<bot>` kv says it is on.

use crate::LockExt;
use crate::hub::Hub;
use crate::store::{BotConfig, Store};
use crate::usage;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const COOLDOWN: Duration = Duration::from_hours(1);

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
}

#[derive(Default)]
pub struct State {
    leases: HashMap<String, Lease>,
    cooled: HashMap<String, Instant>,
}

fn key(bot: &str) -> String {
    format!("rotate.{bot}")
}

fn enabled(store: &Store, bot: &str) -> bool {
    store.kv_get(&key(bot)).as_deref() == Some("1")
}

fn phase(state: &State, profile: &str, now: Instant, disabled: bool) -> Phase {
    if disabled {
        Phase::Disabled
    } else if state.leases.get(profile).is_some_and(|lease| lease.until > now) {
        Phase::Leased
    } else if state.cooled.get(profile).is_some_and(|until| *until > now) {
        Phase::Cooling
    } else {
        Phase::Idle
    }
}

/// The first profile of `bot` this thread may use. `None` leaves the bot's own setup alone.
pub fn pick(hub: &Hub, bot: &BotConfig, thread: &str, now: Instant) -> Option<String> {
    if !enabled(&hub.store, &bot.id) {
        return None;
    }
    let mut state = hub.work.rotate.locked();
    let candidates =
        bot.fallbacks.iter().filter_map(|fallback| fallback.login_profile.clone()).chain(bot.login_profile.clone());
    for profile in candidates {
        if phase(&state, &profile, now, false) != Phase::Idle {
            continue;
        }
        let mut on = bot.clone();
        on.login_profile = Some(profile.clone());
        if usage::spent(hub, &on).is_some() {
            state.cooled.insert(profile, now + COOLDOWN);
            continue;
        }
        state.cooled.remove(&profile);
        state.leases.insert(profile.clone(), Lease { holder: thread.to_owned(), until: now + COOLDOWN });
        return Some(profile);
    }
    None
}

/// Frees the lease a thread held, so another thread can take the profile.
pub fn release(hub: &Hub, thread: &str) {
    let mut state = hub.work.rotate.locked();
    let done: Vec<String> =
        state.leases.iter().filter(|(_, lease)| lease.holder == thread).map(|(profile, _)| profile.clone()).collect();
    for profile in done {
        state.leases.remove(&profile);
        state.cooled.insert(profile, Instant::now() + COOLDOWN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::calls::context::tests::{bot, hub};
    use crate::store::Fallback;

    fn configured() -> BotConfig {
        BotConfig {
            fallbacks: vec![
                Fallback { backend: "claude".into(), login_profile: Some("work".into()), ..Fallback::default() },
                Fallback { backend: "claude".into(), login_profile: Some("side".into()), ..Fallback::default() },
            ],
            ..bot("b", "Bot", "/tmp")
        }
    }

    #[test]
    fn disabled_pick_is_none() {
        let hub = hub();
        assert_eq!(pick(&hub, &configured(), "t1", Instant::now()), None);
    }

    #[test]
    fn two_threads_do_not_share_a_profile() {
        let hub = hub();
        hub.store.kv_set("rotate.b", "1").unwrap();
        let cfg = configured();
        let now = Instant::now();
        let first = pick(&hub, &cfg, "t1", now).unwrap();
        let second = pick(&hub, &cfg, "t2", now).unwrap();
        assert_ne!(first, second);
        assert_eq!(pick(&hub, &cfg, "t3", now), None);
        release(&hub, "t1");
        assert_eq!(phase(&hub.work.rotate.locked(), &first, now, false), Phase::Cooling);
        assert_eq!(pick(&hub, &cfg, "t3", now + COOLDOWN).unwrap_or_default(), second);
    }

    #[test]
    fn lease_cooldown_and_release_on_finish_stop_reclaim() {
        let hub = hub();
        hub.store.kv_set("rotate.b", "1").unwrap();
        let cfg = configured();
        let now = Instant::now();
        let first = pick(&hub, &cfg, "t1", now).unwrap();
        assert!(pick(&hub, &cfg, "t2", now).unwrap() != first, "a second thread gets another profile");
        release(&hub, "t1");
        assert_eq!(phase(&hub.work.rotate.locked(), &first, now, false), Phase::Cooling);
        assert!(pick(&hub, &cfg, "t3", now).is_none(), "the released profile cools down");
        hub.store.kv_delete("rotate.b").unwrap();
        assert_eq!(pick(&hub, &cfg, "t4", now + COOLDOWN), None, "unconfigured rotation is a no-op");
    }
}
