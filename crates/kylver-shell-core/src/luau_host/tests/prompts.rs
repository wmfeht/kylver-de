// SPDX-License-Identifier: MIT

use super::*;

use kylver_services::portal_picker::{PortalCandidate, PortalPickerRequest, PortalSourceKind};

fn check_prompt_mappings() {
    assert_eq!(slice_to_domain(ServiceSlice::Polkit), ServiceDomain::Polkit);
    assert_eq!(
        slice_to_domain(ServiceSlice::PortalPicker),
        ServiceDomain::Portal
    );
    assert_eq!(service_event_topic(ServiceSlice::Polkit), "polkit.changed");
    assert_eq!(
        service_event_topic(ServiceSlice::PortalPicker),
        "portal.changed"
    );
}

fn check_empty_polkit(bridge: &RealHostBridge) {
    // 1. Polkit empty snapshot/state/status/active/queue
    let snap = bridge
        .service_call(
            "kylver.polkit",
            ServiceDomain::Polkit,
            "snapshot",
            Value::Null,
        )
        .expect("polkit.snapshot");
    assert_eq!(snap["registered"], json!(false));
    assert!(snap["active"].is_null());
    let state = bridge
        .service_call("kylver.polkit", ServiceDomain::Polkit, "state", Value::Null)
        .expect("polkit.state");
    assert_eq!(state, snap);
    let status = bridge
        .service_call(
            "kylver.polkit",
            ServiceDomain::Polkit,
            "status",
            Value::Null,
        )
        .expect("polkit.status");
    assert_eq!(status, snap);
    let active_none = bridge
        .service_call(
            "kylver.polkit",
            ServiceDomain::Polkit,
            "active",
            Value::Null,
        )
        .expect("polkit.active");
    assert!(active_none.is_null());
    let queue_empty = bridge
        .service_call("kylver.polkit", ServiceDomain::Polkit, "queue", Value::Null)
        .expect("polkit.queue");
    assert_eq!(queue_empty, json!([]));
}

fn check_identity_selection(bridge: &RealHostBridge) {
    let active = bridge
        .service_call(
            "kylver.polkit",
            ServiceDomain::Polkit,
            "active",
            Value::Null,
        )
        .expect("polkit.active after enqueue");
    assert_eq!(active["cookie"], json!("cookie-alpha"));
    assert_eq!(active["selected_identity"], json!("alice"));
    assert_eq!(active["details"]["program"], json!("/usr/bin/gparted"));

    let selected = bridge
        .service_call(
            "kylver.polkit",
            ServiceDomain::Polkit,
            "select_identity",
            json!(["cookie-alpha", "root"]),
        )
        .expect("polkit.select_identity");
    assert_eq!(selected, json!(true));
    let active_after_sel = bridge
        .service_call(
            "kylver.polkit",
            ServiceDomain::Polkit,
            "active",
            Value::Null,
        )
        .expect("polkit.active after select_identity");
    assert_eq!(active_after_sel["selected_identity"], json!("root"));
}

fn check_invalid_replies_and_cancel(bridge: &RealHostBridge, hub: &ServiceHub) {
    // Submit/respond validation rejects unknown cookie or missing password cleanly
    assert!(
        bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "submit",
                json!(["unknown-cookie", "root", "secret-pw"]),
            )
            .is_err()
    );
    assert!(
        bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "respond",
                json!({ "cookie": "cookie-alpha" }),
            )
            .is_err()
    );

    assert!(
        bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "retry",
                json!("unknown-cookie"),
            )
            .expect("polkit.retry unknown")
            == json!(false)
    );

    let cancelled = bridge
        .service_call(
            "kylver.polkit",
            ServiceDomain::Polkit,
            "cancel",
            json!("cookie-alpha"),
        )
        .expect("polkit.cancel");
    assert_eq!(cancelled, json!(true));
    assert!(hub.polkit().snapshot().active.is_none());
}

fn check_drive_unlock(bridge: &RealHostBridge) {
    // 3. unlock_drive creates a DriveUnlock prompt and returns its cookie
    let drive_cookie = bridge
        .service_call(
            "kylver.polkit",
            ServiceDomain::Polkit,
            "unlock_drive",
            json!(["/dev/nvme0n1p3", "Backup"]),
        )
        .expect("polkit.unlock_drive");
    assert_eq!(drive_cookie, json!("drive-unlock:/dev/nvme0n1p3"));
    assert_eq!(
        bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "cancel",
                Value::Null
            )
            .expect("polkit.cancel active drive unlock"),
        json!(true)
    );
}

fn check_portal_confirmation(bridge: &RealHostBridge, hub: &ServiceHub) {
    // 4. PortalPicker snapshot, active, confirm, cancel round-trip
    let picker_empty = bridge
        .service_call(
            "kylver.portal-picker",
            ServiceDomain::Portal,
            "snapshot",
            Value::Null,
        )
        .expect("portal.snapshot");
    assert_eq!(picker_empty["queue_len"], json!(0));
    assert!(picker_empty["active"].is_null());

    let req1 = PortalPickerRequest {
        request_id: "pick-1".to_owned(),
        app_id: "com.obsproject.Studio".to_owned(),
        mode: kylver_services::portal_picker::PortalPickerMode::ScreenCast,
        allow_monitors: true,
        allow_windows: true,
        multiple: true,
        allow_persist: true,
        cursor_mode: 2,
        wallpaper: None,
        shortcuts: None,
        remote_desktop: None,
        input_capture: None,
        candidates: vec![
            PortalCandidate {
                id: "mon:DP-1".to_owned(),
                kind: PortalSourceKind::Monitor,
                title: "DP-1".to_owned(),
                subtitle: "2560×1440".to_owned(),
                app_id: None,
                width: 2560,
                height: 1440,
                thumbnail_path: None,
                icon_name: None,
                icon_path: None,
            },
            PortalCandidate {
                id: "win:42".to_owned(),
                kind: PortalSourceKind::Window,
                title: "Terminal".to_owned(),
                subtitle: "foot".to_owned(),
                app_id: Some("foot".to_owned()),
                width: 1200,
                height: 800,
                thumbnail_path: None,
                icon_name: None,
                icon_path: None,
            },
        ],
    };
    let mut rx1 = hub.portal_picker().enqueue_test_request(req1);
    let active_pick = bridge
        .service_call(
            "kylver.portal-picker",
            ServiceDomain::Portal,
            "active",
            Value::Null,
        )
        .expect("portal.active");
    assert_eq!(active_pick["request_id"], json!("pick-1"));

    let confirmed = bridge
        .service_call(
            "kylver.portal-picker",
            ServiceDomain::Portal,
            "confirm",
            json!(["pick-1", ["mon:DP-1", "win:42"], true]),
        )
        .expect("portal.confirm");
    assert_eq!(confirmed, json!(true));
    let reply1 = rx1
        .try_recv()
        .expect("pick-1 reply delivered")
        .expect("pick-1 ok");
    assert_eq!(reply1, (true, r#"["mon:DP-1","win:42"]"#.to_owned(), true));
}

fn check_portal_cancel(bridge: &RealHostBridge, hub: &ServiceHub) {
    let req2 = PortalPickerRequest {
        request_id: "pick-2".to_owned(),
        app_id: "firefox".to_owned(),
        mode: kylver_services::portal_picker::PortalPickerMode::ScreenCast,
        allow_monitors: true,
        allow_windows: false,
        multiple: false,
        allow_persist: false,
        cursor_mode: 1,
        wallpaper: None,
        shortcuts: None,
        remote_desktop: None,
        input_capture: None,
        candidates: vec![],
    };
    let mut rx2 = hub.portal_picker().enqueue_test_request(req2);
    let cancelled_pick = bridge
        .service_call(
            "kylver.portal-picker",
            ServiceDomain::Portal,
            "cancel",
            Value::Null,
        )
        .expect("portal.cancel");
    assert_eq!(cancelled_pick, json!(true));
    let reply2 = rx2
        .try_recv()
        .expect("pick-2 reply delivered")
        .expect("pick-2 cancelled reply");
    assert_eq!(reply2, (false, "[]".to_owned(), false));
}

#[test]
fn polkit_and_portal_slice_mappings_and_service_calls_round_trip() {
    use std::collections::BTreeMap;

    use kylver_services::polkit::PolkitIdentity;

    check_prompt_mappings();

    let (bridge, hub, _rx) = make_bridge();

    check_empty_polkit(&bridge);

    // 2. Enqueue Polkit prompt with details & multiple identities, then select_identity & cancel
    let mut details = BTreeMap::new();
    details.insert("program".to_owned(), "/usr/bin/gparted".to_owned());
    let _reply_rx = hub.polkit().enqueue_test_prompt_with_details(
        "cookie-alpha",
        "org.freedesktop.policykit.exec",
        "Authentication is required to run GParted",
        "gparted",
        details,
        vec![
            PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(1000),
                username: "alice".to_owned(),
            },
            PolkitIdentity {
                kind: "unix-user".to_owned(),
                uid: Some(0),
                username: "root".to_owned(),
            },
        ],
    );

    check_identity_selection(&bridge);

    check_invalid_replies_and_cancel(&bridge, &hub);

    check_drive_unlock(&bridge);

    check_portal_confirmation(&bridge, &hub);

    check_portal_cancel(&bridge, &hub);

    hub.stop();
}
