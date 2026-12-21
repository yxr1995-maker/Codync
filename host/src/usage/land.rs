//! Landing a probe's reading, shared by polling and an explicit usage refresh.

use super::{Reader, Reading};
use crate::hub::Hub;

pub(super) fn land_reading(hub: &Hub, reader: &Reader, profile: Option<&str>, reading: Reading, started_at: i64) {
    let now = crate::store::now_ms();
    let mut changed = Vec::new();
    hub.update_usage(|usage| {
        let is_all = matches!(&reading, Reading::All(_));
        usage.land(reader, reader.source, profile, reading);
        if is_all && let Some(windows) = usage.windows(reader.id, profile) {
            changed =
                crate::agent::fallback::rest::reconcile_usage(&hub.store, reader.id, profile, windows, started_at, now);
        }
    });
    for login in changed {
        crate::agent::fallback::tell_bots(hub, &login);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LockExt;
    use crate::agent::fallback::{Reason, login, rest};
    use crate::usage::{Window, services};

    // Most landing tests concern scoping, not probe ordering; start after their cooldown fixture.
    fn land_reading(hub: &Hub, reader: &Reader, profile: Option<&str>, reading: Reading) {
        super::land_reading(hub, reader, profile, reading, crate::store::now_ms());
    }

    fn reader() -> &'static Reader {
        services::reader("claude").expect("a reader")
    }

    #[test]
    fn a_full_reading_reconciles_only_matching_model_rests_to_their_own_reset() {
        let hub = services::tests::hub();
        let now = crate::store::now_ms() - 1;
        let opus = now + 600_000;
        let sonnet = now + 1_200_000;
        rest::record_model(&hub.store, "claude", "opus", Reason::UsageLimit, now, None);
        rest::record_model(&hub.store, "claude", "sonnet", Reason::UsageLimit, now, None);
        rest::record_model(&hub.store, "claude", "haiku", Reason::UsageLimit, now, None);
        rest::record_model(&hub.store, "claude", "fable", Reason::ProviderAuth, now, None);
        let other = login::key("claude", None, Some("other"));
        rest::record_model(&hub.store, &other, "opus", Reason::UsageLimit, now, None);
        land_reading(
            &hub,
            reader(),
            None,
            Reading::All(vec![
                Window::new("seven_day_opus", "Opus", 100.0, Some(opus)),
                Window::new("seven_day_sonnet", "Sonnet", 10.0, Some(sonnet)),
            ]),
        );
        assert_eq!(rest::model_resting(&hub.store, "claude", "opus", now).map(|r| r.until), Some(opus));
        assert!(rest::model_resting(&hub.store, "claude", "sonnet", now).is_none(), "only its model recovered");
        assert!(rest::model_resting(&hub.store, "claude", "haiku", now).is_some(), "no matching window");
        assert_eq!(
            rest::model_resting(&hub.store, "claude", "fable", now).map(|r| r.reason),
            Some(Reason::ProviderAuth)
        );
        assert!(rest::model_resting(&hub.store, &other, "opus", now).is_some(), "another login stays");
    }

    #[test]
    fn a_slow_probe_cannot_clear_a_rest_created_after_it_started() {
        let hub = services::tests::hub();
        let now = crate::store::now_ms();
        let before = rest::record(&hub.store, "claude", Reason::UsageLimit, now, None);
        let reading = || Reading::All(vec![Window::new("five_hour", "5-hour", 10.0, None)]);
        for started_at in [now - 1, now] {
            super::land_reading(&hub, reader(), None, reading(), started_at);
            assert_eq!(rest::get(&hub.store, "claude", now), before);
        }
        super::land_reading(&hub, reader(), None, reading(), now + 1);
        assert!(rest::get(&hub.store, "claude", now).is_none());
    }

    #[test]
    fn unknown_partial_empty_and_unresettable_readings_preserve_usage_rests() {
        let hub = services::tests::hub();
        let now = crate::store::now_ms() - 1;
        land_reading(&hub, reader(), None, Reading::All(vec![Window::new("five_hour", "5-hour", 0.0, None)]));
        let before = rest::record(&hub.store, "claude", Reason::UsageLimit, now, None);
        let model_before = rest::record_model(&hub.store, "claude", "opus", Reason::UsageLimit, now, None);
        for reading in [
            Reading::Unknown,
            Reading::Some(vec![Window::new("five_hour", "5-hour", 0.0, None)]),
            Reading::All(Vec::new()),
            Reading::All(vec![Window::note("cost", "Cost", "$1")]),
            Reading::All(vec![Window::new("five_hour", "5-hour", 100.0, None)]),
        ] {
            land_reading(&hub, reader(), None, reading);
            assert_eq!(rest::get(&hub.store, "claude", now), before);
            assert_eq!(rest::model_resting(&hub.store, "claude", "opus", now), model_before);
        }
    }

    #[test]
    fn legacy_login_rest_clears_only_after_successful_all_windows_recover() {
        let hub = services::tests::hub();
        let now = crate::store::now_ms() - 1;
        hub.store
            .kv_set("rest.claude", &format!(r#"{{"until":{},"reason":"usageLimit","failures":1}}"#, now + 600_000))
            .expect("a legacy rest");
        land_reading(&hub, reader(), None, Reading::Unknown);
        assert!(rest::get(&hub.store, "claude", now).is_some());
        land_reading(&hub, reader(), None, Reading::All(vec![Window::new("five_hour", "5-hour", 10.0, None)]));
        assert!(rest::get(&hub.store, "claude", now).is_none(), "the legacy login recovered");
        assert_eq!(hub.usage.locked().providers[0].checked.failed_at, None);
    }

    #[test]
    fn profile_and_default_readings_reconcile_only_their_own_login() {
        let hub = services::tests::hub();
        let now = crate::store::now_ms() - 1;
        let work = login::key("claude", None, Some("work"));
        hub.update_usage(|usage| {
            usage.list_login_profiles(reader(), Some("Default".into()), vec![("work".into(), "Work".into())]);
        });
        rest::record(&hub.store, "claude", Reason::UsageLimit, now, None);
        rest::record_model(&hub.store, "claude", "opus", Reason::UsageLimit, now, None);
        rest::record(&hub.store, &work, Reason::UsageLimit, now, None);
        rest::record_model(&hub.store, &work, "opus", Reason::UsageLimit, now, None);
        let recovered =
            [Window::new("five_hour", "5-hour", 0.0, None), Window::new("seven_day_opus", "Opus", 0.0, None)];

        land_reading(&hub, reader(), Some("work"), Reading::All(recovered.to_vec()));
        assert!(rest::get(&hub.store, "claude", now).is_some(), "a profile reading leaves the default login alone");
        assert!(rest::model_resting(&hub.store, "claude", "opus", now).is_some());
        assert!(rest::get(&hub.store, &work, now).is_none(), "the profile's own login recovered");
        assert!(rest::model_resting(&hub.store, &work, "opus", now).is_none());

        rest::record(&hub.store, "claude", Reason::UsageLimit, now, None);
        rest::record_model(&hub.store, "claude", "opus", Reason::UsageLimit, now, None);
        rest::record(&hub.store, &work, Reason::UsageLimit, now, None);
        rest::record_model(&hub.store, &work, "opus", Reason::UsageLimit, now, None);
        land_reading(&hub, reader(), None, Reading::All(recovered.to_vec()));
        assert!(rest::get(&hub.store, "claude", now).is_none(), "the default login recovered");
        assert!(rest::model_resting(&hub.store, "claude", "opus", now).is_none());
        assert!(rest::get(&hub.store, &work, now).is_some(), "a default reading leaves the profile alone");
        assert!(rest::model_resting(&hub.store, &work, "opus", now).is_some());
    }

    #[test]
    fn a_login_rest_ignores_model_scoped_resets_but_clears_when_all_reported_windows_recover() {
        let hub = services::tests::hub();
        let now = crate::store::now_ms() - 1;
        rest::record(&hub.store, "claude", Reason::UsageLimit, now, None);
        land_reading(
            &hub,
            reader(),
            None,
            Reading::All(vec![
                Window::new("five_hour", "5-hour", 100.0, Some(now + 60_000)),
                Window::new("seven_day_opus", "Opus", 100.0, Some(now + 3_000_000)),
            ]),
        );
        assert_eq!(rest::get(&hub.store, "claude", now).map(|r| r.until), Some(now + 60_000));
        land_reading(&hub, reader(), None, Reading::All(vec![Window::new("five_hour", "5-hour", 10.0, None)]));
        assert!(rest::get(&hub.store, "claude", now).is_none());
    }
}
