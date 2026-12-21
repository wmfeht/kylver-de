// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn service_read_covers_all_fifteen_domains() {
    let (bridge, _hub, _rx) = make_bridge();
    let domains = [
        ServiceDomain::Compositor,
        ServiceDomain::Theme,
        ServiceDomain::Clock,
        ServiceDomain::Config,
        ServiceDomain::Launcher,
        ServiceDomain::Tray,
        ServiceDomain::Media,
        ServiceDomain::Network,
        ServiceDomain::Power,
        ServiceDomain::PipeWire,
        ServiceDomain::Idle,
        ServiceDomain::Fcitx5,
        ServiceDomain::Bluetooth,
        ServiceDomain::Clipboard,
        ServiceDomain::Notifications,
    ];
    for domain in domains {
        let val = bridge
            .service_read(domain)
            .unwrap_or_else(|e| panic!("service_read({domain:?}) failed: {e}"));
        assert!(
            val.is_object(),
            "expected JSON object for domain {domain:?}, got {val:?}"
        );
    }
}

#[test]
fn service_call_routes_compositor_launcher_and_theme_to_dispatcher() {
    let (bridge, _hub, rx) = make_bridge();

    bridge
        .service_call(
            "test-ext",
            ServiceDomain::Compositor,
            "switch_workspace",
            json!({ "workspace": 3 }),
        )
        .expect("switch_workspace");
    assert_eq!(
        rx.try_recv().expect("ws action"),
        ShellAction::SwitchWorkspace(3)
    );

    bridge
        .service_call(
            "test-ext",
            ServiceDomain::Compositor,
            "cycle_layout",
            json!({}),
        )
        .expect("cycle_layout");
    assert_eq!(
        rx.try_recv().expect("layout action"),
        ShellAction::CycleLayout
    );

    bridge
        .service_call(
            "test-ext",
            ServiceDomain::Compositor,
            "focus_window",
            json!({ "window_id": 42 }),
        )
        .expect("focus_window");
    assert_eq!(
        rx.try_recv().expect("focus action"),
        ShellAction::FocusWindow(42)
    );

    bridge
        .service_call(
            "test-ext",
            ServiceDomain::Launcher,
            "show",
            json!({ "route": "apps" }),
        )
        .expect("launcher show");
    assert_eq!(
        rx.try_recv().expect("launcher action"),
        ShellAction::ShowLauncher(Some("apps".to_owned()))
    );

    bridge
        .service_call("test-ext", ServiceDomain::Theme, "reload", json!({}))
        .expect("theme reload");
    assert_eq!(
        rx.try_recv().expect("reload action"),
        ShellAction::ReloadTheme
    );
}

#[test]
fn service_call_routes_notifications_and_clipboard_to_offline_hub() {
    let (bridge, hub, _rx) = make_bridge();

    let id = bridge
        .notifications_send_test("notif-ext")
        .expect("send_test");
    assert!(id > 0);

    let dnd_after = bridge
        .service_call(
            "notif-ext",
            ServiceDomain::Notifications,
            "toggle_dnd",
            json!({}),
        )
        .expect("toggle_dnd");
    assert_eq!(dnd_after, json!(true));
    assert!(hub.notifications().is_dnd());

    let dismissed = bridge
        .service_call(
            "notif-ext",
            ServiceDomain::Notifications,
            "dismiss",
            json!({ "id": id }),
        )
        .expect("dismiss");
    assert_eq!(dismissed, json!(true));

    bridge
        .service_call(
            "clip-ext",
            ServiceDomain::Clipboard,
            "copy",
            json!({ "text": "hello kylver" }),
        )
        .expect("clipboard copy");
    let list = bridge
        .service_call("clip-ext", ServiceDomain::Clipboard, "list", json!({}))
        .expect("clipboard list");
    assert!(
        list.as_array()
            .is_some_and(|arr| arr.iter().any(|e| e["text"] == "hello kylver"))
    );
}

#[test]
fn service_call_marks_notifications_read_and_validates_ids() {
    let (bridge, hub, _rx) = make_bridge();
    let ingest = |app: &str, summary: &str| {
        hub.notifications()
            .ingest(kylver_services::notifications::IncomingNotification {
                app_name: app.to_owned(),
                summary: summary.to_owned(),
                expire_timeout: -1,
                ..Default::default()
            })
            .id
    };
    let first = ingest("Mail", "First");
    let second = ingest("Chat", "Second");
    let third = ingest("CI", "Third");

    let marked = bridge
        .service_call(
            "notif-ext",
            ServiceDomain::Notifications,
            "mark_read",
            json!({ "id": first }),
        )
        .expect("mark_read");
    assert_eq!(marked, json!(true));
    assert_eq!(hub.notifications().snapshot().unread_count, 2);

    assert_eq!(
        bridge
            .service_call(
                "notif-ext",
                ServiceDomain::Notifications,
                "mark_read_ids",
                json!({ "ids": [second, third, second] }),
            )
            .expect("mark_read_ids"),
        json!(2)
    );
    assert_eq!(hub.notifications().snapshot().unread_count, 0);

    for (method, params) in [
        ("mark_read", json!({})),
        ("mark_read", json!({ "id": 0 })),
        ("mark_read_ids", json!({})),
        ("mark_read_ids", json!({ "ids": [0] })),
    ] {
        assert!(
            bridge
                .service_call("notif-ext", ServiceDomain::Notifications, method, params)
                .is_err(),
            "expected invalid argument error for {method}"
        );
    }
}

fn check_settings_actions(rx: &mpsc::Receiver<ShellAction>) {
    assert_eq!(
        rx.try_recv().expect("action 1"),
        ShellAction::OpenSettings(Some("notifications".to_owned()))
    );
    assert_eq!(
        rx.try_recv().expect("action 2"),
        ShellAction::OpenSettings(Some("appearance".to_owned()))
    );
    assert_eq!(
        rx.try_recv().expect("action 3"),
        ShellAction::OpenSettings(None)
    );
}

#[test]
fn open_settings_ui_and_launcher_calls_dispatch_open_settings_action() {
    let (tx, rx) = mpsc::channel();
    let hub = ServiceHub::offline();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bridge = RealHostBridge::new(hub, ShellDispatcher::from_mpsc(tx), popups)
        .with_offline_io_sandbox(true);

    let res1 = bridge
        .ui_command(
            "kylver.notifications",
            UiCommand::Custom {
                name: "open_settings".to_owned(),
                payload: json!({ "page": "notifications" }),
            },
        )
        .expect("ui open_settings");
    assert_eq!(res1["ok"], true);

    let res2 = bridge
        .service_call(
            "kylver.launcher",
            ServiceDomain::Launcher,
            "settings",
            json!({ "page": "appearance" }),
        )
        .expect("launcher settings");
    assert_eq!(res2["ok"], true);

    let res3 = bridge
        .service_call(
            "kylver.launcher",
            ServiceDomain::Launcher,
            "settings",
            json!({}),
        )
        .expect("launcher settings bare");
    assert_eq!(res3["ok"], true);

    check_settings_actions(&rx);
}

#[test]
fn bluetooth_service_calls_validate_args_and_fail_fast_when_offline() {
    let (bridge, _hub, _rx) = make_bridge();

    let status = bridge
        .service_call(
            "kylver.bluetooth",
            ServiceDomain::Bluetooth,
            "status",
            json!({}),
        )
        .expect("bluetooth status");
    assert_eq!(status["available"], json!(false));

    for (method, params) in [
        ("set_powered", json!({ "powered": true })),
        ("set_discovery", json!({ "discovering": true })),
        ("connect", json!({ "address": "AA:BB:CC:DD:EE:01" })),
        ("disconnect", json!({ "address": "AA:BB:CC:DD:EE:01" })),
        ("pair", json!({ "address": "AA:BB:CC:DD:EE:01" })),
        ("remove", json!({ "address": "AA:BB:CC:DD:EE:01" })),
        (
            "set_trusted",
            json!({ "address": "AA:BB:CC:DD:EE:01", "trusted": true }),
        ),
    ] {
        let err = bridge
            .service_call("kylver.bluetooth", ServiceDomain::Bluetooth, method, params)
            .expect_err("offline bluetooth mutation must fail fast");
        assert!(
            matches!(err, HostError::OperationFailed(_)),
            "expected OperationFailed for {method}, got {err:?}"
        );
    }

    let bad_arg = bridge
        .service_call(
            "kylver.bluetooth",
            ServiceDomain::Bluetooth,
            "connect",
            json!({}),
        )
        .expect_err("missing address must fail with InvalidArgument");
    assert!(matches!(bad_arg, HostError::InvalidArgument(_)));
}
