//! Reconcile only a probe's complete, successful reading, never cached or partial windows.

use super::{PREFIX, Rest, login, model};
use crate::store::Store;
use crate::usage::{Window, for_model};
use rusqlite::params;

/// Reconcile one login's usage rests atomically with respect to other rest writers. The caller holds the usage lock
/// from landing the complete reading until this returns, so another reading can't replace its windows midway.
/// Only logins whose stored rest actually changed are returned, once each, for notification after dropping the lock.
pub(crate) fn reconcile(
    store: &Store,
    backend: &str,
    profile: Option<&str>,
    windows: &[Window],
    started_at: i64,
    now: i64,
) -> Vec<String> {
    let result = store.with_immediate(|tx| {
        let rows = tx
            .prepare("SELECT k, v FROM kv WHERE substr(k, 1, length(?1)) = ?1 OR substr(k, 1, length(?2)) = ?2")?
            .query_map(params![PREFIX, model::PREFIX], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut changed = Vec::new();
        for (stored_key, value) in rows {
            let target = stored_key.strip_prefix(model::PREFIX).and_then(|s| s.split_once('.'));
            let Some((login, model)) = target
                .map(|(login, model)| (login, Some(model)))
                .or_else(|| stored_key.strip_prefix(PREFIX).map(|login| (login, None)))
            else {
                continue;
            };
            let is_custom_login = profile.is_none() && login.contains('#');
            if is_custom_login
                || codync_agent::backends::agent_id(login::backend_of(login))
                    != codync_agent::backends::agent_id(backend)
                || login::login_profile(login) != profile
            {
                continue;
            }
            let Ok(mut rest) = serde_json::from_str::<Rest>(&value) else { continue };
            // A probe that was already running when the failure occurred isn't evidence of recovery.
            // A flapped rest is deliberately longer than the quota's reset: don't undo that debounce.
            if rest.reason != super::Reason::UsageLimit || rest.until <= now || started_at <= rest.since || rest.flapped
            {
                continue;
            }
            let matching = target_windows(backend, model, windows);
            match state(&matching, now) {
                State::Unknown => continue,
                State::Recovered => {
                    super::clear_key(tx, &stored_key)?;
                }
                State::Limited => {
                    let Some(until) = latest_reset(&matching, now).filter(|until| *until != rest.until) else {
                        continue;
                    };
                    rest.until = until;
                    tx.execute(
                        "UPDATE kv SET v = ?2 WHERE k = ?1",
                        params![stored_key, serde_json::to_string(&rest)?],
                    )?;
                }
            }
            changed.push(login.to_owned());
        }
        changed.sort();
        changed.dedup();
        Ok(changed)
    });
    result.unwrap_or_else(|error| {
        tracing::warn!(error = format!("{error:#}"), "couldn't reconcile usage rests");
        Vec::new()
    })
}

/// A model rest needs its own quota, not merely a recovered shared login window. On Antigravity the reader
/// explicitly maps quota ids to model families; unknown model ids must match a reported quota before they can clear.
fn target_windows(backend: &str, model: Option<&str>, windows: &[Window]) -> Vec<Window> {
    use codync_agent::models_chain::{self, Family};
    let backend = codync_agent::backends::agent_id(backend);
    if let Some(model) = model {
        let matching = for_model(backend, windows, model);
        if backend == "claude" {
            let Some(own) = Family::of(backend, Some(model)).and_then(Family::scoped_window) else {
                return Vec::new();
            };
            if !matching.iter().any(|w| w.id == own) {
                return Vec::new();
            }
        }
        return matching;
    }
    windows
        .iter()
        .filter(|w| {
            if backend == "antigravity" {
                matches!(w.id.as_str(), "five_hour" | "seven_day" | "claude_five_hour" | "claude_seven_day")
            } else {
                !models_chain::is_scoped(&w.id)
            }
        })
        .cloned()
        .collect()
}

enum State {
    /// No target limit windows, an invalid value, or a full window without a future reset.
    Unknown,
    Recovered,
    Limited,
}

fn state(windows: &[Window], now: i64) -> State {
    let limits: Vec<_> = windows.iter().filter(|w| w.text.is_none()).collect();
    if limits.is_empty() || limits.iter().any(|w| !w.percent.is_finite()) {
        return State::Unknown;
    }
    let full = limits.iter().filter(|w| w.percent >= 99.5);
    let mut limited = false;
    for window in full {
        if window.resets_at.is_none_or(|at| at <= now) {
            return State::Unknown;
        }
        limited = true;
    }
    if limited { State::Limited } else { State::Recovered }
}

/// The latest future reset among full limit windows, never a note or another model's quota.
fn latest_reset(windows: &[Window], now: i64) -> Option<i64> {
    windows
        .iter()
        .filter(|w| w.text.is_none() && w.percent >= 99.5)
        .filter_map(|w| w.resets_at)
        .filter(|at| *at > now)
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::fallback::{Reason, rest};

    fn store() -> Store {
        Store::open(std::path::Path::new(":memory:")).expect("a store")
    }

    #[test]
    fn matching_model_windows_use_the_latest_full_reset_and_notify_once_per_login() {
        let store = store();
        rest::record_model(&store, "claude", "opus", Reason::UsageLimit, 1, Some(10_000));
        rest::record_model(&store, "claude", "sonnet", Reason::UsageLimit, 1, Some(10_000));
        let windows = [
            Window::new("five_hour", "5-hour", 100.0, Some(2_000)),
            Window::new("seven_day_opus", "Opus", 100.0, Some(3_000)),
            Window::new("seven_day_sonnet", "Sonnet", 100.0, Some(4_000)),
            Window::new("seven_day", "Weekly", 50.0, Some(5_000)),
        ];
        assert_eq!(reconcile(&store, "claude", None, &windows, 2, 2), ["claude"]);
        assert_eq!(rest::model_resting(&store, "claude", "opus", 1).map(|r| r.until), Some(3_000));
        assert_eq!(rest::model_resting(&store, "claude", "sonnet", 1).map(|r| r.until), Some(4_000));
        assert!(reconcile(&store, "claude", None, &windows, 2, 2).is_empty(), "identical deadlines notify nobody");
        let reset =
            [Window::new("seven_day_opus", "Opus", 99.49, None), Window::new("seven_day_sonnet", "Sonnet", 0.0, None)];
        assert_eq!(reconcile(&store, "claude", None, &reset, 2, 2), ["claude"]);
        assert!(rest::model_resting(&store, "claude", "opus", 1).is_none());
        assert!(rest::model_resting(&store, "claude", "sonnet", 1).is_none());
        assert!(reconcile(&store, "claude", None, &reset, 2, 2).is_empty(), "cleared only once");
    }

    #[test]
    fn antigravity_profiles_and_dotted_models_keep_other_families_and_reasons() {
        let store = store();
        let profile = login::key("antigravity", None, Some("work"));
        let other = login::key("antigravity", None, Some("side"));
        for (login, model) in [
            (profile.as_str(), "claude-sonnet-4.5"),
            (profile.as_str(), "gemini-4-argon"),
            (profile.as_str(), "unknown"),
            (other.as_str(), "claude-sonnet-4.5"),
            ("antigravity", "claude-sonnet-4.5"),
        ] {
            rest::record_model(&store, login, model, Reason::UsageLimit, 1, Some(5_000));
        }
        let other_reason = rest::record_model(&store, &profile, "gpt-oss", Reason::OutOfCredits, 1, None);
        let login_rest = rest::record(&store, &profile, Reason::NotStarting, 1, None);
        let windows = [
            Window::new("claude_five_hour", "Claude", 0.0, None),
            Window::new("five_hour", "Gemini", 100.0, Some(3_000)),
            Window::new("argon", "Argon", 100.0, Some(4_000)),
        ];
        assert_eq!(reconcile(&store, "antigravity", Some("work"), &windows, 2, 2), [profile.as_str()]);
        assert!(rest::model_resting(&store, &profile, "claude-sonnet-4.5", 1).is_none());
        assert_eq!(rest::model_resting(&store, &profile, "gemini-4-argon", 1).map(|r| r.until), Some(4_000));
        for login in [&other, "antigravity"] {
            assert!(rest::model_resting(&store, login, "claude-sonnet-4.5", 1).is_some());
        }
        assert!(rest::model_resting(&store, &profile, "unknown", 1).is_some(), "no matching window");
        assert_eq!(rest::model_resting(&store, &profile, "gpt-oss", 1), other_reason);
        assert_eq!(rest::get(&store, &profile, 1), login_rest);
    }

    #[test]
    fn a_reading_must_be_newer_than_the_cooldown_and_below_threshold_to_clear_it() {
        let store = store();
        rest::record_model(&store, "claude", "opus", Reason::UsageLimit, 10, Some(5_000));
        rest::record_model(&store, "claude", "sonnet", Reason::UsageLimit, 10, Some(5_000));
        let reset = [Window::new("seven_day_opus", "Opus", 0.0, None)];
        for started_at in [9, 10] {
            assert!(reconcile(&store, "claude", None, &reset, started_at, 11).is_empty(), "old or same-time probe");
            assert!(rest::model_resting(&store, "claude", "opus", 11).is_some());
        }
        let five_hour = [Window::new("five_hour", "5-hour", 0.0, None)];
        assert!(
            reconcile(&store, "claude", None, &five_hour, 11, 11).is_empty(),
            "the shared login window cannot clear a model rest"
        );
        assert!(rest::model_resting(&store, "claude", "opus", 11).is_some());
        let sonnet = [Window::new("seven_day_sonnet", "Sonnet", 0.0, None)];
        assert_eq!(reconcile(&store, "claude", None, &sonnet, 11, 11), ["claude"]);
        assert!(rest::model_resting(&store, "claude", "opus", 11).is_some(), "not the Opus window");
        assert!(rest::model_resting(&store, "claude", "sonnet", 11).is_none(), "its own window can clear it");
        rest::record_model(&store, "claude", "sonnet", Reason::UsageLimit, 10, Some(5_000));
        assert_eq!(reconcile(&store, "claude", None, &reset, 11, 11), ["claude"]);
        assert!(rest::model_resting(&store, "claude", "opus", 11).is_none());
        assert!(rest::model_resting(&store, "claude", "sonnet", 11).is_some(), "missing Sonnet window is not evidence");
    }

    #[test]
    fn a_new_complete_login_read_clears_legacy_usage_rest_but_not_non_usage_or_profile_rests() {
        let store = store();
        let work = login::key("claude", None, Some("work"));
        let custom = login::key("claude", Some("claude --custom"), None);
        rest::record(&store, &custom, Reason::UsageLimit, 10, Some(5_000));
        rest::record_model(&store, &custom, "opus", Reason::UsageLimit, 10, Some(5_000));
        rest::record(&store, "claude", Reason::UsageLimit, 10, Some(5_000));
        rest::record(&store, &work, Reason::UsageLimit, 10, Some(5_000));
        rest::record(&store, "claude", Reason::OutOfCredits, 10, None);
        assert!(
            reconcile(&store, "claude", None, &[Window::new("five_hour", "5-hour", 0.0, None)], 11, 11).is_empty(),
            "login-wide recovery cannot clear an unmatched model rest"
        );
        assert!(rest::get(&store, "claude", 11).is_some(), "newer non-usage cooldown is preserved");
        assert!(rest::get(&store, &work, 11).is_some(), "default login does not clear a profile");

        rest::record(&store, "claude", Reason::UsageLimit, 20, Some(5_000));
        assert_eq!(
            reconcile(&store, "claude", None, &[Window::new("five_hour", "5-hour", 0.0, None)], 21, 21),
            ["claude"]
        );
        assert!(rest::get(&store, "claude", 21).is_none());
        assert!(rest::get(&store, &work, 21).is_some(), "default usage clear is login-scoped");
        assert!(rest::get(&store, &custom, 21).is_some(), "default login does not clear a custom command login");
        assert!(rest::model_resting(&store, &custom, "opus", 21).is_some());
    }

    #[test]
    fn threshold_invalid_values_and_past_resets_never_imply_recovery() {
        let store = store();
        let before = rest::record_model(&store, "claude", "opus", Reason::UsageLimit, 1, Some(10_000));
        for (percent, resets) in [(99.5, None), (100.0, Some(1)), (f64::NAN, None), (f64::INFINITY, None)] {
            let windows = [Window::new("seven_day_opus", "Opus", percent, resets)];
            assert_eq!(reconcile(&store, "claude", None, &windows, 2, 2), [] as [String; 0]);
            assert_eq!(rest::model_resting(&store, "claude", "opus", 2), before);
        }
        assert_eq!(
            reconcile(&store, "claude", None, &[Window::new("seven_day_opus", "Opus", 99.49, None)], 2, 2),
            ["claude"]
        );
    }

    #[test]
    fn recovery_uses_only_login_windows_and_keeps_flap_debounce() {
        let store = store();
        rest::record(&store, "claude", Reason::UsageLimit, 1, Some(10_000));
        let windows = [
            Window::new("five_hour", "5-hour", 10.0, None),
            Window::new("seven_day_opus", "Opus", 100.0, Some(20_000)),
        ];
        store.kv_set("back.claude", r#"{"at":2,"wait":10000}"#).expect("return marker");
        assert_eq!(reconcile(&store, "claude", None, &windows, 2, 2), ["claude"]);
        assert!(store.kv_get("back.claude").is_some(), "a clear doesn't consume the return marker");
        let before = rest::record(&store, "claude", Reason::UsageLimit, 3, Some(10_000));
        assert!(before.expect("a rest").flapped);
        for windows in [windows.to_vec(), vec![Window::new("five_hour", "5-hour", 100.0, Some(5_000))]] {
            assert_eq!(reconcile(&store, "claude", None, &windows, 4, 4), [] as [String; 0]);
            assert_eq!(rest::get(&store, "claude", 4), before, "neither clear nor retime undoes the debounce");
        }
    }

    #[test]
    fn uncertain_windows_and_scoped_only_limits_never_clear_a_login_rest() {
        let store = store();
        let before = rest::record(&store, "claude", Reason::UsageLimit, 1, None);
        for windows in [
            vec![],
            vec![Window::note("cost", "Cost", "$1")],
            vec![Window::new("five_hour", "5-hour", f64::NAN, None)],
            vec![Window::new("five_hour", "5-hour", 100.0, None)],
            vec![Window::new("seven_day_opus", "Opus", 100.0, Some(2_000))],
            vec![Window::new("seven_day_opus", "Opus", 0.0, None)],
            vec![Window::new("five_hour", "5-hour", 99.5, Some(1))],
            vec![
                Window::new("five_hour", "5-hour", 100.0, Some(2_000)),
                Window::new("seven_day", "Weekly", 100.0, None),
            ],
        ] {
            assert_eq!(reconcile(&store, "claude", None, &windows, 2, 2), [] as [String; 0]);
            assert_eq!(rest::get(&store, "claude", 1), before);
        }
        for reason in [
            Reason::OutOfCredits,
            Reason::SignedOut,
            Reason::NotStarting,
            Reason::RateLimited,
            Reason::Overloaded,
            Reason::OutOfCredits,
        ] {
            let before = rest::record(&store, "claude", reason, 1, None);
            let recovered = [Window::new("five_hour", "5-hour", 0.0, None)];
            let model_before = rest::record_model(&store, "claude", "opus", reason, 1, None);
            let mut recovered = recovered.to_vec();
            recovered.push(Window::new("seven_day_opus", "Opus", 0.0, None));
            assert_eq!(reconcile(&store, "claude", None, &recovered, 2, 2), [] as [String; 0]);
            assert_eq!(rest::get(&store, "claude", 1), before, "only usage-limit rests reconcile");
            assert_eq!(rest::model_resting(&store, "claude", "opus", 1), model_before);
        }
    }
}
