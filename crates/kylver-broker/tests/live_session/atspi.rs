// SPDX-License-Identifier: MIT

#[path = "atspi_mock.rs"]
mod atspi_mock;

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use kylver_broker::binding;
use kylver_broker::images::ImageStore;
use kylver_broker::live_session::{LiveEndpoints, LiveOpenRequest, LiveSession, atspi};
use kylver_protocol::automation::command::{
    Annotation, Find, Inspect, Mode, Screenshot, Selector, Snapshot, Strategy, Subject, Within,
};
use kylver_protocol::automation::{Coverage, Delivery};
use serde_json::Value;

use self::atspi_mock::{
    AtSpiHarness, HIDDEN_PATH, PASSWORD_PATH, SAVE_PATH, SEARCH_PATH, ZERO_PATH,
    spawn_matching_compositor,
};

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

    let save = win
        .controls
        .iter()
        .find(|c| c.object_path == SAVE_PATH)
        .expect("save");
    assert_eq!(save.name.as_deref(), Some("Save"));
    assert!(save.actionable);

    let search = win
        .controls
        .iter()
        .find(|c| c.object_path == SEARCH_PATH)
        .expect("search");
    assert_eq!(search.name.as_deref(), Some("Search query"));
    assert_eq!(
        search.bounds_window_relative,
        Some([20.0, 80.0, 200.0, 28.0])
    );

    let password = win
        .controls
        .iter()
        .find(|c| c.object_path == PASSWORD_PATH)
        .expect("password");
    assert_eq!(password.name, None);
}

fn open_test_live_session(
    harness: &AtSpiHarness,
    comp_path: PathBuf,
    client_sock: &UnixStream,
) -> (LiveSession, ImageStore) {
    let exe = std::env::current_exe().expect("exe");
    let endpoints = LiveEndpoints {
        dbus_address: harness.session_bus.address.clone(),
        shell_exe: exe.clone(),
        compositor_socket: comp_path,
        compositor_exe: Some(exe),
    };
    let caps = ["inspect".to_owned(), "capture".to_owned()];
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
    let images = ImageStore::with_export_dir(live.export_dir_path().expect("export").into());
    (live, images)
}

fn annotated_screenshot_req(win_ref: String) -> Screenshot {
    Screenshot {
        surface: None,
        window: Some(win_ref),
        region_px: None,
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
    assert_eq!(found["matches"][0]["name"], "Save");
}

#[test]
fn live_session_exposes_atspi_names_in_inspect_find_and_annotated_screenshot() {
    let harness = AtSpiHarness::start();
    let comp_path = harness.session_bus.dir.path().join("control.broker.live");
    let comp = spawn_matching_compositor(comp_path.clone(), std::process::id());
    let (client_sock, _peer) = harness.session_bus.client_socket("client.sock");
    let (mut live, mut images) = open_test_live_session(&harness, comp_path, &client_sock);

    let snap = live
        .desktop_snapshot(&Snapshot {
            scope: None,
            changes_since: None,
            max_items: None,
        })
        .expect("snapshot");
    let win_ref = snap["focused_window"].as_str().expect("w1").to_owned();

    let (granted, atspi_snap) = live.doctor_windows();
    let bindings = binding::classify_windows(&granted, &atspi_snap);
    assert_eq!(bindings[0].readiness.coverage, Coverage::Complete);

    verify_inspect_and_find(&mut live, &win_ref);

    let shot = live
        .ui_screenshot(&annotated_screenshot_req(win_ref), &mut images)
        .expect("annotated screenshot");
    let marks = shot["control_map"]["marks"].as_array().expect("marks");
    assert_eq!(marks.len(), 3, "{shot}");
    assert_eq!(marks[0]["mark"], 1);
    assert!(marks.iter().any(|m: &Value| m["name"] == "Save"));
    assert!(marks.iter().any(|m: &Value| m["name"] == "Search query"));
    assert!(
        marks
            .iter()
            .any(|m: &Value| m["role"] == "password text" && m["name"].is_null())
    );
    assert!(!shot.to_string().contains("super-secret-password"));

    drop(live);
    let _ = comp.join();
}
