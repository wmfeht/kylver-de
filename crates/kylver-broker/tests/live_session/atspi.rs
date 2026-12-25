// SPDX-License-Identifier: MIT

#[path = "atspi_compositor.rs"]
mod atspi_compositor;
#[path = "atspi_mock.rs"]
mod atspi_mock;

use std::num::NonZeroU32;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use kylver_broker::binding;
use kylver_broker::images::ImageStore;
use kylver_broker::live_session::{LiveEndpoints, LiveOpenRequest, LiveSession, atspi};
use kylver_protocol::automation::command::{
    Annotation, Event as InputEvent, Find, Input, Inspect, Mode, Recipient, Screenshot, Selector,
    Snapshot, Strategy, Subject, Within,
};
use kylver_protocol::automation::{ControlMap, Coverage, Delivery, NameStatus, TargetRef};
use kylver_protocol::ipc::broker::live::LiveInputEvent;
use serde_json::Value;

use self::atspi_compositor::spawn_compositor_for_app;
use self::atspi_mock::{
    AtSpiHarness, HIDDEN_PATH, NEW_TAB_PATH, PANEL_PATH, PASSWORD_PATH, ROLE_ID_PASSWORD_PATH,
    SAVE_PATH, SCRATCH_ITEM_PATH, SEARCH_PATH, TOGGLE_SIDEBAR_PATH, ZERO_PATH,
};

const DEMO_APP_ID: &str = "org.example.AtSpiDemo";

#[test]
fn atspi_tree_walk_discovers_controls_filters_and_redacts_password() {
    let harness = AtSpiHarness::start();
    let snapshot = atspi::probe_atspi_snapshot_at(&harness.session_bus.address);
    assert!(snapshot.reachable());
    assert_eq!(snapshot.windows.len(), 1);
    let win = &snapshot.windows[0];
    assert_eq!(win.pid.get(), std::process::id());
    assert_eq!(win.app_id.as_deref(), Some("org.example.AtSpiDemo"));
    assert_eq!(win.bounds_window_relative, Some([0.0, 0.0, 400.0, 300.0]));
    assert!(!win.ambiguous_subtree);
    assert_eq!(
        harness.metrics.password_name_reads.load(Ordering::SeqCst),
        0
    );

    let paths: Vec<&str> = win
        .controls
        .iter()
        .map(|c| c.object_path.as_str())
        .collect();
    assert!(paths.contains(&SAVE_PATH));
    assert!(paths.contains(&SEARCH_PATH));
    assert!(paths.contains(&PASSWORD_PATH));
    assert!(!paths.contains(&HIDDEN_PATH));
    assert!(!paths.contains(&ZERO_PATH));

    let save = find_ctrl(&win.controls, SAVE_PATH);
    assert_eq!(save.name.as_deref(), Some("Save"));
    assert!(save.actionable);

    let search = find_ctrl(&win.controls, SEARCH_PATH);
    assert_eq!(search.name.as_deref(), Some("Search query"));
    assert_eq!(
        search.bounds_window_relative,
        Some([20.0, 80.0, 200.0, 28.0])
    );

    let password = find_ctrl(&win.controls, PASSWORD_PATH);
    assert_eq!(password.name, None);
}

#[test]
fn atspi_cycle_marks_window_ambiguous() {
    let harness = AtSpiHarness::start_cyclic();
    let snapshot = atspi::probe_atspi_snapshot_at(&harness.session_bus.address);
    assert!(snapshot.reachable());
    assert_eq!(snapshot.windows.len(), 1);
    assert!(snapshot.windows[0].ambiguous_subtree);
}

#[test]
fn doctor_windows_skips_atspi_probe_without_inspect_or_when_revoked() {
    let harness = AtSpiHarness::start();
    let comp_path = harness.session_bus.dir.path().join("control.broker.live");
    let comp = spawn_compositor_for_app(comp_path.clone(), std::process::id(), DEMO_APP_ID);
    let (client_sock, _peer) = harness.session_bus.client_socket("client.sock");
    let (mut live, _) = open_test_live_session(&harness, comp_path, &client_sock, &["capture"]);
    let (granted, atspi_snap) = live.doctor_windows();
    assert!(granted.is_empty());
    assert!(!atspi_snap.bus_reachable);
    assert_eq!(harness.metrics.get_address_calls.load(Ordering::SeqCst), 0);
    drop(live);
    comp.join();

    let comp_path2 = harness.session_bus.dir.path().join("control.broker.rev");
    let comp2 = spawn_compositor_for_app(comp_path2.clone(), std::process::id(), DEMO_APP_ID);
    let (client_sock2, _peer2) = harness.session_bus.client_socket("client2.sock");
    let (mut live2, _) = open_test_live_session(&harness, comp_path2, &client_sock2, &["inspect"]);
    live2.revoke();
    let (granted2, atspi_snap2) = live2.doctor_windows();
    assert!(granted2.is_empty());
    assert!(!atspi_snap2.bus_reachable);
    assert_eq!(harness.metrics.get_address_calls.load(Ordering::SeqCst), 0);
    drop(live2);
    comp2.join();
}

#[test]
fn live_session_exposes_atspi_names_in_inspect_find_and_annotated_screenshot() {
    let harness = AtSpiHarness::start();
    let comp_path = harness.session_bus.dir.path().join("control.broker.live");
    let comp = spawn_compositor_for_app(comp_path.clone(), std::process::id(), DEMO_APP_ID);
    let (client_sock, _peer) = harness.session_bus.client_socket("client.sock");
    let caps = ["inspect", "capture"];
    let (mut live, images) = open_test_live_session(&harness, comp_path, &client_sock, &caps);
    let mut images = images.expect("export store");
    let win_ref = focused_window(&mut live);

    let (granted, atspi_snap) = live.doctor_windows();
    let bindings = binding::classify_windows(&granted, &atspi_snap);
    assert_eq!(bindings[0].readiness.coverage, Coverage::Complete);
    verify_inspect_and_find(&mut live, &win_ref);

    let shot = live
        .ui_screenshot(&annotated_screenshot_req(win_ref, None), &mut images)
        .expect("annotated screenshot");
    let typed: ControlMap =
        serde_json::from_value(shot["control_map"].clone()).expect("typed ControlMap");
    assert_eq!(typed.marks.len(), 3, "{shot}");
    assert_eq!(typed.marks[0].mark.get(), 1);
    assert!(
        typed
            .marks
            .iter()
            .any(|m| m.control.name.as_deref() == Some("Save"))
    );
    assert!(
        typed
            .marks
            .iter()
            .any(|m| m.control.name.as_deref() == Some("Search query"))
    );
    assert!(typed.marks.iter().any(|m| {
        m.control.role == "password text"
            && m.control.name.is_none()
            && m.control.name_status == NameStatus::Redacted
    }));
    assert!(!shot.to_string().contains("super-secret-password"));
    drop(live);
    comp.join();
}

#[test]
fn cropped_annotated_screenshot_shifts_origin_for_mark_input() {
    let harness = AtSpiHarness::start();
    let comp_path = harness.session_bus.dir.path().join("control.broker.crop");
    let comp = spawn_compositor_for_app(comp_path.clone(), std::process::id(), DEMO_APP_ID);
    let (client_sock, _peer) = harness.session_bus.client_socket("client.sock");
    let caps = ["inspect", "capture", "foreground_input"];
    let (mut live, images) = open_test_live_session(&harness, comp_path, &client_sock, &caps);
    let mut images = images.expect("export store");
    let win_ref = focused_window(&mut live);

    let shot = live
        .ui_screenshot(
            &annotated_screenshot_req(win_ref, Some([10, 20, 200, 150])),
            &mut images,
        )
        .expect("cropped shot");
    let typed: ControlMap =
        serde_json::from_value(shot["control_map"].clone()).expect("typed ControlMap");
    let save = typed
        .marks
        .iter()
        .find(|m| m.control.name.as_deref() == Some("Save"))
        .expect("save mark");
    assert_eq!(save.control.bounds_px, [10, 10, 100, 32]);
    assert_eq!(save.control.bounds_logical, [120.0, 130.0, 100.0, 32.0]);

    click_mark(&mut live, &typed.capture, save.mark);
    let events = comp.last_events.lock().expect("events").clone();
    assert!(matches!(
        events.first(),
        Some(LiveInputEvent::PointerClick { x, y, .. })
            if (*x - 170.0).abs() < 0.01 && (*y - 146.0).abs() < 0.01
    ));
    drop(live);
    comp.join();
}

#[test]
fn role_id_only_atspi_binds_reverse_dns_app_id_and_emits_marks() {
    let harness = AtSpiHarness::start_role_id_only();
    let snapshot = atspi::probe_atspi_snapshot_at(&harness.session_bus.address);
    assert!(snapshot.reachable());
    let win = &snapshot.windows[0];
    assert_eq!(win.app_id.as_deref(), Some("strata"));
    assert_eq!(
        harness.metrics.password_name_reads.load(Ordering::SeqCst),
        0
    );
    let paths: Vec<&str> = win
        .controls
        .iter()
        .map(|c| c.object_path.as_str())
        .collect();
    assert!(!paths.contains(&PANEL_PATH));
    for expected in [
        NEW_TAB_PATH,
        TOGGLE_SIDEBAR_PATH,
        SCRATCH_ITEM_PATH,
        ROLE_ID_PASSWORD_PATH,
    ] {
        assert!(paths.contains(&expected), "missing {expected}");
    }
    assert_eq!(find_ctrl(&win.controls, ROLE_ID_PASSWORD_PATH).name, None);

    let comp_path = harness.session_bus.dir.path().join("control.broker.roleid");
    let comp = spawn_compositor_for_app(
        comp_path.clone(),
        std::process::id(),
        "io.github.lgse.Strata",
    );
    let (client_sock, _peer) = harness.session_bus.client_socket("client.sock");
    let (mut live, images) =
        open_test_live_session(&harness, comp_path, &client_sock, &["inspect", "capture"]);
    let mut images = images.expect("export store");
    let win_ref = focused_window(&mut live);

    let (granted, atspi_snap) = live.doctor_windows();
    let bindings = binding::classify_windows(&granted, &atspi_snap);
    assert_eq!(bindings[0].readiness.coverage, Coverage::Complete);
    verify_role_id_inspect_find_and_shot(&mut live, &mut images, &win_ref);
    assert_eq!(
        harness.metrics.password_name_reads.load(Ordering::SeqCst),
        0
    );
    drop(live);
    comp.join();
}

fn verify_role_id_inspect_find_and_shot(
    live: &mut LiveSession,
    images: &mut ImageStore,
    win_ref: &str,
) {
    let inspected = live
        .ui_inspect(&Inspect {
            subject: Subject::Bound {
                target: win_ref.to_owned(),
            },
            max_items: None,
            depth: None,
            cursor: None,
            include_non_actionable: false,
        })
        .expect("inspect");
    let text = inspected.to_string();
    for expected in ["\"New tab\"", "\"Toggle sidebar\"", "\"scratch\""] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("super-secret-password"));

    let found = live
        .ui_find(&Find {
            within: Within::Window {
                window: win_ref.to_owned(),
            },
            selector: Selector::Named {
                role: "push button".into(),
                name: "new tab".into(),
            },
        })
        .expect("find");
    assert_eq!(found["matches"].as_array().expect("matches").len(), 1);

    let shot = live
        .ui_screenshot(&annotated_screenshot_req(win_ref.to_owned(), None), images)
        .expect("annotated screenshot");
    let typed: ControlMap =
        serde_json::from_value(shot["control_map"].clone()).expect("typed ControlMap");
    assert_eq!(typed.marks.len(), 4, "{shot}");
    for expected in ["New tab", "Toggle sidebar", "scratch"] {
        assert!(
            typed
                .marks
                .iter()
                .any(|m| m.control.name.as_deref() == Some(expected)),
            "missing mark {expected}"
        );
    }
    assert!(typed.marks.iter().any(|m| {
        m.control.role == "password text"
            && m.control.name.is_none()
            && m.control.name_status == NameStatus::Redacted
    }));
    assert!(!shot.to_string().contains("super-secret-password"));
}

fn find_ctrl<'a>(controls: &'a [binding::AtSpiControl], path: &str) -> &'a binding::AtSpiControl {
    controls
        .iter()
        .find(|c| c.object_path == path)
        .expect("control")
}

fn focused_window(live: &mut LiveSession) -> String {
    let snap = live
        .desktop_snapshot(&Snapshot {
            scope: None,
            changes_since: None,
            max_items: None,
        })
        .expect("snapshot");
    snap["focused_window"].as_str().expect("w1").to_owned()
}

fn click_mark(live: &mut LiveSession, capture: &str, mark: NonZeroU32) {
    live.input_perform(&Input {
        recipient: Recipient::Control(TargetRef::Mark {
            capture: capture.to_owned(),
            mark,
        }),
        route: None,
        expected_revision: None,
        expect_focus: None,
        events: vec![InputEvent::Click { click: true }],
    })
    .expect("click mark");
}

fn open_test_live_session(
    harness: &AtSpiHarness,
    comp_path: PathBuf,
    client_sock: &UnixStream,
    raw_caps: &[&str],
) -> (LiveSession, Option<ImageStore>) {
    let exe = std::env::current_exe().expect("exe");
    let endpoints = LiveEndpoints {
        dbus_address: harness.session_bus.address.clone(),
        shell_exe: exe.clone(),
        compositor_socket: comp_path,
        compositor_exe: Some(exe),
    };
    let caps: Vec<String> = raw_caps.iter().map(|s| (*s).to_owned()).collect();
    let live = LiveSession::open(
        &endpoints,
        LiveOpenRequest {
            client: client_sock,
            session_id: "sess-atspi",
            isolation: "local-unconfined",
            capabilities: &caps,
            deadline: Instant::now() + Duration::from_secs(10),
        },
    )
    .expect("live session");
    let images = live
        .export_dir_path()
        .map(|path| ImageStore::with_export_dir(path.into()));
    (live, images)
}

fn annotated_screenshot_req(win_ref: String, region_px: Option<[u32; 4]>) -> Screenshot {
    Screenshot {
        surface: None,
        window: Some(win_ref),
        region_px,
        max_width_px: None,
        annotate: Some(Annotation {
            mode: Mode::Interactive,
            previous_capture: None,
            strategy: Strategy::Deterministic,
            labels: Some(true),
            max_marks: Some(16),
            offset: None,
            role: None,
            name_suffix: None,
            action: None,
            intent: None,
            send_crop: false,
        }),
        delivery: Delivery::Handle,
        dry_run: false,
    }
}

fn verify_inspect_and_find(live: &mut LiveSession, win_ref: &str) {
    let inspected = live
        .ui_inspect(&Inspect {
            subject: Subject::Bound {
                target: win_ref.to_owned(),
            },
            max_items: None,
            depth: None,
            cursor: None,
            include_non_actionable: false,
        })
        .expect("inspect");
    let inspect_str = inspected.to_string();
    assert!(inspect_str.contains("\"Save\""), "{inspect_str}");
    assert!(inspect_str.contains("\"Search query\""), "{inspect_str}");
    assert!(!inspect_str.contains("super-secret-password"));

    let found = live
        .ui_find(&Find {
            within: Within::Window {
                window: win_ref.to_owned(),
            },
            selector: Selector::Named {
                role: "push button".into(),
                name: "save".into(),
            },
        })
        .expect("find");
    assert_eq!(found["matches"].as_array().expect("matches").len(), 1);
    assert_eq!(found["matches"][0]["name"], Value::String("Save".into()));
}
