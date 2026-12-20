// SPDX-License-Identifier: MIT

use super::*;

mod charge;
mod usage;

#[test]
fn prop_f64_rejects_non_finite_dbus_values() {
    let mut map: HashMap<String, OwnedValue> = HashMap::new();
    map.insert("finite".to_owned(), OwnedValue::from(42.5_f64));
    map.insert("nan".to_owned(), OwnedValue::from(f64::NAN));
    map.insert("inf".to_owned(), OwnedValue::from(f64::INFINITY));
    map.insert("neg_inf".to_owned(), OwnedValue::from(f64::NEG_INFINITY));

    assert_eq!(prop_f64(&map, "finite"), Some(42.5));
    for key in ["nan", "inf", "neg_inf", "missing"] {
        assert_eq!(prop_f64(&map, key), None, "{key}");
    }
}

#[test]
fn session_power_action_parsing_and_logind_can_replies() {
    for (action, tag) in [
        (SessionPowerAction::Lock, "lock"),
        (SessionPowerAction::Logout, "logout"),
        (SessionPowerAction::Suspend, "suspend"),
        (SessionPowerAction::Reboot, "reboot"),
        (SessionPowerAction::Shutdown, "shutdown"),
    ] {
        assert_eq!(action.as_str(), tag);
        assert_eq!(SessionPowerAction::parse(tag), Some(action));
        assert_eq!(
            SessionPowerAction::parse(&tag.to_ascii_uppercase()),
            Some(action)
        );
    }
    for (alias, action) in [
        ("poweroff", SessionPowerAction::Shutdown),
        ("power-off", SessionPowerAction::Shutdown),
        ("restart", SessionPowerAction::Reboot),
    ] {
        assert_eq!(SessionPowerAction::parse(alias), Some(action));
    }
    assert_eq!(SessionPowerAction::parse("unknown"), None);
    for reply in ["yes", "challenge", "  YES "] {
        assert!(logind_can_result_is_allowed(reply), "{reply:?}");
    }
    for reply in ["no", "na", ""] {
        assert!(!logind_can_result_is_allowed(reply), "{reply:?}");
    }
}

#[tokio::test]
async fn offline_power_service_records_session_actions_and_capabilities() {
    let svc = PowerService::offline();
    assert_eq!(svc.capabilities(), PowerCapabilities::all_allowed());
    assert_eq!(
        svc.probe_capabilities().await,
        PowerCapabilities::all_allowed()
    );

    let custom_caps = PowerCapabilities {
        can_suspend: true,
        can_reboot: false,
        can_poweroff: true,
    };
    svc.set_capabilities(custom_caps);
    assert_eq!(svc.capabilities(), custom_caps);
    assert_eq!(svc.probe_capabilities().await, custom_caps);

    svc.suspend().await.expect("offline suspend");
    svc.reboot().await.expect("offline reboot");
    svc.power_off().await.expect("offline shutdown");
    svc.execute_session_action(SessionPowerAction::Logout)
        .await
        .expect("offline logout");

    assert_eq!(
        svc.recorded_session_actions(),
        vec![
            SessionPowerAction::Suspend,
            SessionPowerAction::Reboot,
            SessionPowerAction::Shutdown,
            SessionPowerAction::Logout,
        ]
    );
    let drained = svc.take_recorded_session_actions();
    assert_eq!(drained.len(), 4);
    assert!(svc.recorded_session_actions().is_empty());
}

#[tokio::test]
async fn with_usage_path_stays_offline_and_records_session_actions_before_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_path = dir.path().join("battery/usage.json");
    let svc = PowerService::with_usage_path(usage_path);

    // Before `start()` is invoked, `with_usage_path` must stay offline and never touch
    // the host system D-Bus for Suspend/Reboot/PowerOff or capability probing.
    assert_eq!(svc.probe_capabilities().await, PowerCapabilities::default());
    svc.suspend()
        .await
        .expect("pre-start suspend records offline");
    svc.reboot()
        .await
        .expect("pre-start reboot records offline");
    svc.power_off()
        .await
        .expect("pre-start shutdown records offline");

    assert_eq!(
        svc.recorded_session_actions(),
        vec![
            SessionPowerAction::Suspend,
            SessionPowerAction::Reboot,
            SessionPowerAction::Shutdown,
        ]
    );
}
