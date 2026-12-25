// SPDX-License-Identifier: MIT

use super::*;
use crate::overlay_host::{PopoutKind, PopupCardSpec};

type RecordedCommands = Arc<Mutex<Vec<(String, Vec<String>)>>>;
#[test]
fn capture_overlay_preserves_open_start_menu_bar_popup_and_modal() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let launcher_commands = mount_menu(&mut runtime);
    let capture_commands = mount_capture(&mut runtime);
    open_overlays(&mut runtime, &records, &launcher_commands);
    show_capture(&mut runtime, &launcher_commands);
    check_capture_focus(&records, &capture_commands);
    cancel_capture(&mut runtime, &records, &capture_commands);
    // 3. Start Menu remains cleanly dismissible after capture cancels.
    runtime.handle_launcher_command("close", None);
    assert!(
        !runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .driver
            .is_visible(),
        "Start Menu must close cleanly after capture ends"
    );
    assert_eq!(
        records
            .lock()
            .expect("records")
            .keyboard_modes
            .iter()
            .rev()
            .find(|(id, _)| id == DEFAULT_LAUNCHER_PANEL_ID)
            .map(|(_, m)| *m),
        Some(KeyboardMode::None),
        "closing Start Menu must release exclusive keyboard mode"
    );
}

fn mount_menu(runtime: &mut TestHost) -> RecordedCommands {
    let launcher_commands: RecordedCommands = Arc::new(Mutex::new(Vec::new()));
    let launcher_cmds_cb = Arc::clone(&launcher_commands);
    let launcher_driver = RunePanelComponent::new(
        SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID),
        MockPanelState::default(),
        mock_panel_view,
    )
    .expect("launcher driver")
    .with_on_command(move |_state, action, args, _disp| {
        launcher_cmds_cb
            .lock()
            .expect("launcher_commands lock")
            .push((action.to_owned(), args.to_vec()));
        Ok(serde_json::json!({ "ok": true }))
    });
    runtime
        .mount_panel(Box::new(launcher_driver), None)
        .expect("mount launcher");

    let popup_spec = SurfaceSpec {
        panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
        role: PanelRole::Panel,
        layer: SurfaceLayer::Top,
        placement: crate::surface::SurfacePlacement::FullScreen,
        exclusive_zone: None,
        keyboard_mode: KeyboardMode::OnDemand,
        initially_visible: false,
        glass_blur_px: 16,
        glass_opacity_u8: 238,
    };
    let popup_driver =
        RunePanelComponent::new(popup_spec, MockPanelState::default(), mock_panel_view)
            .expect("popup driver");
    runtime
        .mount_panel(Box::new(popup_driver), None)
        .expect("mount luau-panel");

    let modal_spec = SurfaceSpec {
        panel_id: LUAU_MODAL_SURFACE_ID.to_owned(),
        role: PanelRole::Modal,
        layer: SurfaceLayer::Overlay,
        placement: crate::surface::SurfacePlacement::FullScreen,
        exclusive_zone: None,
        keyboard_mode: KeyboardMode::Exclusive,
        initially_visible: false,
        glass_blur_px: 18,
        glass_opacity_u8: 238,
    };
    let modal_driver =
        RunePanelComponent::new(modal_spec, MockPanelState::default(), mock_panel_view)
            .expect("modal driver");
    runtime
        .mount_panel(Box::new(modal_driver), None)
        .expect("mount luau-modal");

    launcher_commands
}

fn mount_capture(runtime: &mut TestHost) -> RecordedCommands {
    let capture_commands: RecordedCommands = Arc::new(Mutex::new(Vec::new()));
    let capture_cmds_cb = Arc::clone(&capture_commands);
    let capture_driver = RunePanelComponent::new(
        SurfaceSpec::capture_overlay(),
        MockPanelState::default(),
        mock_panel_view,
    )
    .expect("capture overlay driver")
    .with_on_command(move |_state, action, args, _disp| {
        capture_cmds_cb
            .lock()
            .expect("capture_commands lock")
            .push((action.to_owned(), args.to_vec()));
        Ok(serde_json::json!({ "ok": true }))
    });
    runtime
        .mount_panel(Box::new(capture_driver), None)
        .expect("mount capture-overlay");

    capture_commands
}

fn open_overlays(runtime: &mut TestHost, records: &Records, launcher_commands: &RecordedCommands) {
    // Open Start Menu, an anchored bar popup, and a modal before starting capture.
    runtime.handle_launcher_command("show", None);
    runtime.set_panel_visibility(LUAU_PANEL_SURFACE_ID, true);
    let _ = runtime.popups.lock().expect("popups lock").request_popout(
        PopoutKind::Card(PopupCardSpec {
            owner_id: "kylver.audio".to_owned(),
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            section: BarSection::Right,
            anchor_rect: LogicalRect {
                x: 1320.0,
                y: 0.0,
                width: 48.0,
                height: 30.0,
            },
            size: (320.0, 260.0),
            max_height: None,
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size: (1440.0, 900.0),
            monitor_global_id: None,
            outside_click_dismiss: true,
        }),
        false,
        Instant::now(),
    );
    runtime.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);

    // Simulate an active key repeat on Start Menu right before capture starts.
    let launcher_key = runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
        .wayland
        .surface_key();
    runtime.held_repeat = Some(HeldRepeatKey {
        surface_key: launcher_key,
        raw_keycode: 30,
        event: KeyEvent::from(Key::Text("a".to_owned())),
        next_fire: Instant::now() + Duration::from_millis(50),
    });

    records.lock().expect("records").visibilities.clear();
    records.lock().expect("records").keyboard_modes.clear();
    launcher_commands.lock().expect("launcher_commands").clear();
}

fn show_capture(runtime: &mut TestHost, launcher_commands: &RecordedCommands) {
    // 1. Compositor triggers screenshot capture overlay (`Print` / `Mod+Shift+S`).
    runtime.wayland.push_event(WaylandEvent::CaptureCommand {
        action: "overlay".to_owned(),
        args_json: r#"{"mode":"screenshot"}"#.to_owned(),
    });
    runtime.process_wayland_events();

    assert!(
        runtime.panels[CAPTURE_OVERLAY_SURFACE_ID]
            .driver
            .is_visible(),
        "capture-overlay must become visible"
    );
    assert!(
        runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .driver
            .is_visible(),
        "Start Menu (launcher) must stay visible when screenshot capture starts"
    );

    check_popout(
        runtime,
        "bar popup (luau-panel) must stay visible when screenshot capture starts",
        "PopupCoordinator must keep the active bar popout open during capture",
    );
    assert!(
        runtime.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible(),
        "luau-modal must stay visible when screenshot capture starts"
    );
    assert!(
        runtime.held_repeat.is_none(),
        "opening capture-overlay must clear any held key repeat from underlying panels"
    );
    assert!(
        launcher_commands
            .lock()
            .expect("launcher_commands")
            .is_empty(),
        "launcher must not receive close command when capture-overlay opens"
    );
}

fn check_capture_focus(records: &Records, capture_commands: &RecordedCommands) {
    {
        let rec = records.lock().expect("records");

        check_underlying_visibility(&rec);
        assert!(
            rec.visibilities
                .contains(&(CAPTURE_OVERLAY_SURFACE_ID.to_owned(), true)),
            "capture-overlay must emit set_visible(true)"
        );
        assert!(
            rec.keyboard_modes.contains(&(
                CAPTURE_OVERLAY_SURFACE_ID.to_owned(),
                KeyboardMode::Exclusive
            )),
            "capture-overlay must request KeyboardMode::Exclusive while visible"
        );
    }
    assert_eq!(
        *capture_commands.lock().expect("capture_commands"),
        vec![("show".to_owned(), vec!["screenshot".to_owned()])]
    );
}

fn cancel_capture(runtime: &mut TestHost, records: &Records, capture_commands: &RecordedCommands) {
    // 2. Cancelling capture hides capture-overlay with KeyboardMode::None and leaves Start
    //    Menu, bar popup, and modal cleanly visible and usable.
    records.lock().expect("records").visibilities.clear();
    records.lock().expect("records").keyboard_modes.clear();
    runtime.handle_action(ShellAction::CloseCaptureOverlay);

    assert!(
        !runtime.panels[CAPTURE_OVERLAY_SURFACE_ID]
            .driver
            .is_visible(),
        "cancelling capture must hide capture-overlay"
    );
    assert!(
        runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .driver
            .is_visible(),
        "Start Menu must remain visible after cancelling capture"
    );

    check_popout(
        runtime,
        "bar popup must remain visible after cancelling capture",
        "active popout owner must remain intact after cancelling capture",
    );
    {
        let rec = records.lock().expect("records");
        assert!(
            rec.visibilities
                .contains(&(CAPTURE_OVERLAY_SURFACE_ID.to_owned(), false)),
            "capture-overlay must emit set_visible(false) on cancel"
        );
        assert!(
            rec.keyboard_modes
                .contains(&(CAPTURE_OVERLAY_SURFACE_ID.to_owned(), KeyboardMode::None)),
            "capture-overlay must drop to KeyboardMode::None on cancel"
        );
    }
    assert_eq!(
        *capture_commands.lock().expect("capture_commands"),
        vec![
            ("show".to_owned(), vec!["screenshot".to_owned()]),
            ("close".to_owned(), Vec::new()),
        ]
    );
}

#[test]
fn capture_overlay_completion_keeps_start_menu_visible_for_screenshot() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    mount_screenshot_panels(&mut runtime);
    // Open Start Menu, then open screenshot overlay via ShellAction.
    runtime.handle_launcher_command("show", None);
    runtime.handle_action(ShellAction::OpenCaptureOverlay(Some(
        "screenshot".to_owned(),
    )));
    assert!(
        runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .driver
            .is_visible()
    );
    assert!(
        runtime.panels[CAPTURE_OVERLAY_SURFACE_ID]
            .driver
            .is_visible()
    );

    // Complete screenshot (exact sequence emitted by `CaptureOverlayState::commit_capture`):
    // CloseCaptureOverlay followed by CaptureRequest("screenshot", ...).
    let payload = r#"{"kind":"screenshot","target":{"kind":"full-screen"},"include_cursor":false,"copy_to_clipboard":true,"save_path":null}"#;
    runtime.handle_action(ShellAction::CloseCaptureOverlay);
    runtime.handle_action(ShellAction::CaptureRequest {
        action: "screenshot".to_owned(),
        args_json: payload.to_owned(),
    });

    assert!(
        !runtime.panels[CAPTURE_OVERLAY_SURFACE_ID]
            .driver
            .is_visible(),
        "capture-overlay must be hidden before compositor captures screenshot"
    );
    assert!(
        runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .driver
            .is_visible(),
        "Start Menu must stay visible when CaptureRequest runs so it appears in the screenshot"
    );

    check_screenshot_keyboard_modes(&runtime);
    assert_eq!(
        records.lock().expect("records").capture_requests,
        vec![("screenshot".to_owned(), payload.to_owned())]
    );

    // Toggling Start Menu afterwards closes it cleanly.
    runtime.handle_launcher_command("toggle", None);
    assert!(
        !runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .driver
            .is_visible()
    );
}

fn mount_screenshot_panels(runtime: &mut TestHost) {
    let launcher_driver = RunePanelComponent::new(
        SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID),
        MockPanelState::default(),
        mock_panel_view,
    )
    .expect("launcher driver");
    runtime
        .mount_panel(Box::new(launcher_driver), None)
        .expect("mount launcher");

    let capture_driver = RunePanelComponent::new(
        SurfaceSpec::capture_overlay(),
        MockPanelState::default(),
        mock_panel_view,
    )
    .expect("capture driver");
    runtime
        .mount_panel(Box::new(capture_driver), None)
        .expect("mount capture-overlay");
}

fn check_popout(runtime: &TestHost, visibility_message: &str, owner_message: &str) {
    assert!(
        runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
        "{visibility_message}"
    );
    assert_eq!(
        runtime.popups.lock().expect("popups").active_popout_owner(),
        Some("kylver.audio"),
        "{owner_message}"
    );
}

fn check_underlying_visibility(rec: &MockRecords) {
    assert!(
        !rec.visibilities
            .iter()
            .any(|(id, vis)| id == DEFAULT_LAUNCHER_PANEL_ID && !*vis),
        "launcher must never emit set_visible(false) when capture starts: {:?}",
        rec.visibilities
    );
    assert!(
        !rec.visibilities
            .iter()
            .any(|(id, vis)| id == LUAU_PANEL_SURFACE_ID && !*vis),
        "luau-panel must never emit set_visible(false) when capture starts: {:?}",
        rec.visibilities
    );
}

fn check_screenshot_keyboard_modes(runtime: &TestHost) {
    assert_eq!(
        runtime.panels[DEFAULT_LAUNCHER_PANEL_ID].last_keyboard_mode,
        Some(KeyboardMode::Exclusive),
        "Start Menu retains KeyboardMode::Exclusive so compositor restores keyboard focus cleanly"
    );
    assert_eq!(
        runtime.panels[CAPTURE_OVERLAY_SURFACE_ID].last_keyboard_mode,
        Some(KeyboardMode::None),
        "capture-overlay must drop to KeyboardMode::None on completion"
    );
}

#[test]
fn annotate_screenshot_spawns_configured_template_safely_without_shell_expansion() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("fake-annotator.sh");
    let arg_log = dir.path().join("argv.log");
    let marker = dir.path().join("injected");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            arg_log.display()
        ),
    )
    .expect("write script");
    let mut perms = std::fs::metadata(&script).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");

    let (mut runtime, _) = new_test_host(DisplayCutouts::empty());
    let mut snap = runtime.hub.snapshot();
    snap.config.capture.annotate_command =
        format!("'{}' -f {{input}} -o {{output}}", script.display());
    runtime.latest_snapshot = Arc::new(snap);

    let input = dir
        .path()
        .join(format!("shot $(touch {}).png", marker.display()));
    std::fs::create_dir_all(input.parent().expect("parent")).expect("create parent dirs");
    std::fs::write(&input, b"png").expect("write dummy screenshot");
    let expected_output = dir
        .path()
        .join(format!("shot $(touch {})-annotated.png", marker.display()));

    runtime.handle_action(ShellAction::AnnotateScreenshot(
        input.to_string_lossy().into_owned(),
    ));

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !arg_log.exists() {
        std::thread::sleep(Duration::from_millis(15));
    }
    let logged = std::fs::read_to_string(&arg_log).expect("annotator should write argv log");
    let args: Vec<&str> = logged.lines().collect();
    assert_eq!(
        args,
        vec![
            "-f",
            input.to_str().expect("utf8 input"),
            "-o",
            expected_output.to_str().expect("utf8 output"),
        ]
    );
    assert!(!marker.exists(), "shell metacharacters must never execute");
}

#[test]
fn annotate_screenshot_missing_binary_reports_error_toast() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("shot.png");
    std::fs::write(&input, b"png").expect("write dummy screenshot");

    let (mut runtime, _) = new_test_host(DisplayCutouts::empty());
    let missing_bin = "kylver-nonexistent-annotator-280";
    let mut snap = runtime.hub.snapshot();
    snap.config.capture.annotate_command = format!("{missing_bin} {{input}} {{output}}");
    runtime.latest_snapshot = Arc::new(snap);

    runtime.handle_action(ShellAction::AnnotateScreenshot(
        input.to_string_lossy().into_owned(),
    ));

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut found = false;
    while Instant::now() < deadline {
        let toasts = runtime.hub.snapshot().notifications.active_toasts.clone();
        if let Some(toast) = toasts.iter().find(|t| t.summary() == "Capture Error") {
            assert!(toast.record.body_plain.contains(missing_bin));
            assert!(
                toast
                    .record
                    .body_plain
                    .contains("[capture].annotate_command")
            );
            assert_eq!(
                toast.record.urgency,
                kylver_services::NotificationUrgency::Critical
            );
            found = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(found, "missing annotator must post a Capture Error toast");
}

#[test]
fn screenshot_saved_with_annotate_flag_records_toast_and_launches_annotator() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("fake-satty.sh");
    let arg_log = dir.path().join("satty-argv.log");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            arg_log.display()
        ),
    )
    .expect("write script");
    let mut perms = std::fs::metadata(&script).expect("stat").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");

    let (mut runtime, _) = new_test_host(DisplayCutouts::empty());
    let mut snap = runtime.hub.snapshot();
    snap.config.capture.annotate_command = format!(
        "'{}' --filename {{input}} --output-filename {{output}}",
        script.display()
    );
    runtime.latest_snapshot = Arc::new(snap);

    let input = dir.path().join("direct.png");
    std::fs::write(&input, b"png").expect("write dummy screenshot");
    let expected_output = dir.path().join("direct-annotated.png");
    runtime.wayland.push_event(WaylandEvent::CaptureEvent(
        kylver_protocol::ipc::CaptureEventPayload::ScreenshotSaved {
            path: input.to_string_lossy().into_owned(),
            hdr_path: None,
            width: 640,
            height: 480,
            copied_to_clipboard: true,
            annotate: true,
        },
    ));
    runtime.process_wayland_events();

    let toast_snap = runtime.hub.snapshot().notifications;
    assert_eq!(toast_snap.active_toasts.len(), 1);
    assert_eq!(toast_snap.active_toasts[0].summary(), "Screenshot Saved");

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !arg_log.exists() {
        std::thread::sleep(Duration::from_millis(15));
    }
    let logged = std::fs::read_to_string(&arg_log).expect("direct annotate should launch editor");
    assert_eq!(
        logged.lines().collect::<Vec<_>>(),
        vec![
            "--filename",
            input.to_str().expect("utf8 input"),
            "--output-filename",
            expected_output.to_str().expect("utf8 output"),
        ]
    );
}

#[test]
fn luau_notification_annotate_action_dispatches_annotate_screenshot() {
    use kylver_luau::HostBridge;

    let hub = ServiceHub::offline();
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let bridge = crate::luau_host::RealHostBridge::new(
        hub.clone(),
        dispatcher,
        Arc::new(std::sync::Mutex::new(
            crate::overlay_host::PopupCoordinator::new(),
        )),
    );

    hub.record_capture_event(kylver_protocol::ipc::CaptureEventPayload::ScreenshotSaved {
        path: "/tmp/center-shot.png".to_owned(),
        hdr_path: None,
        width: 1920,
        height: 1080,
        copied_to_clipboard: false,
        annotate: false,
    });
    let toast_id = hub.snapshot().notifications.active_toasts[0].id();
    let ok = bridge
        .notifications_invoke_action("kylver.notifications", toast_id, "annotate")
        .expect("invoke annotate action");
    assert!(ok);
    assert_eq!(
        rx.try_recv().expect("dispatched action"),
        ShellAction::AnnotateScreenshot("/tmp/center-shot.png".to_owned())
    );
}

#[test]
fn annotate_screenshot_missing_file_reports_error_toast() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("deleted.png");
    let (runtime, _) = new_test_host(DisplayCutouts::empty());

    runtime.annotate_screenshot(missing.to_string_lossy().into_owned());

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut found = false;
    while Instant::now() < deadline {
        let toasts = runtime.hub.snapshot().notifications.active_toasts.clone();
        if let Some(toast) = toasts.iter().find(|t| t.summary() == "Capture Error") {
            assert!(toast.record.body_plain.contains("no longer exists"));
            assert!(
                toast
                    .record
                    .body_plain
                    .contains(missing.to_str().expect("utf8 path"))
            );
            found = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        found,
        "missing screenshot file must post a Capture Error toast"
    );
}

#[test]
fn luau_notification_annotate_action_without_path_reports_error_toast() {
    use kylver_luau::HostBridge;

    let hub = ServiceHub::offline();
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let bridge = crate::luau_host::RealHostBridge::new(
        hub.clone(),
        dispatcher,
        Arc::new(std::sync::Mutex::new(
            crate::overlay_host::PopupCoordinator::new(),
        )),
    );

    let outcome = hub
        .notifications()
        .ingest(kylver_services::IncomingNotification {
            app_name: "Kylver Capture".to_owned(),
            summary: "Screenshot Saved".to_owned(),
            body: "missing.png".to_owned(),
            actions: vec![
                kylver_services::SCREENSHOT_ANNOTATE_ACTION_KEY.to_owned(),
                "Annotate".to_owned(),
            ],
            ..kylver_services::IncomingNotification::default()
        });
    let ok = bridge
        .notifications_invoke_action("kylver.notifications", outcome.id, "annotate")
        .expect("invoke annotate action");
    assert!(ok);
    assert!(rx.try_recv().is_err(), "no AnnotateScreenshot should fire");
    assert!(
        hub.snapshot()
            .notifications
            .active_toasts
            .iter()
            .any(|t| t.summary() == "Capture Error")
    );
}

#[test]
fn luau_notification_stash_resume_retry_action_dispatches_retry_resume_window() {
    use kylver_luau::HostBridge;

    let hub = ServiceHub::offline();
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let bridge = crate::luau_host::RealHostBridge::new(
        hub.clone(),
        dispatcher,
        Arc::new(std::sync::Mutex::new(
            crate::overlay_host::PopupCoordinator::new(),
        )),
    );

    let key = kylver_services::stash_resume_retry_action_key(77);
    let outcome = hub
        .notifications()
        .ingest(kylver_services::IncomingNotification {
            app_name: "Kylver".to_owned(),
            summary: "Couldn’t resume firefox".to_owned(),
            actions: vec![key.clone(), "Retry".to_owned()],
            ..kylver_services::IncomingNotification::default()
        });
    let ok = bridge
        .notifications_invoke_action("kylver.notifications", outcome.id, &key)
        .expect("invoke retry action");
    assert!(ok);
    assert_eq!(
        rx.try_recv().expect("dispatched action"),
        ShellAction::RetryResumeWindow(77)
    );
}
