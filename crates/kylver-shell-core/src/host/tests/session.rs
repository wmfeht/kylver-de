// SPDX-License-Identifier: MIT

use super::*;
use crate::overlay_host::{PopoutKind, PopupCardSpec};

type ModalCommandRecord = (String, Vec<String>);
type ModalCalls = Arc<Mutex<Vec<ModalCommandRecord>>>;

#[test]
fn host_runtime_session_actions_dismiss_overlays_open_confirm_modal_lock_and_logout() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    mount_overlays(&mut runtime);
    let modal_calls = mount_confirmation_modal(&mut runtime);
    failed_modal(&mut runtime, &records);
    restore_overlays(&mut runtime, &modal_calls);
    confirm_reboot(&mut runtime, &modal_calls);
    check_lock_and_logout(&mut runtime, &records, &modal_calls);
    check_confirmation_config(&mut runtime, &modal_calls);
    // 7. ExecuteSessionAction(Logout) falls back to `should_quit = true` when compositor
    // transport does not support `quit_session()`.
    let (mut fallback_runtime, fallback_records) = new_test_host(DisplayCutouts::empty());
    fallback_runtime.wayland.quit_session_supported = false;
    fallback_runtime.handle_action(ShellAction::ExecuteSessionAction(
        SessionPowerAction::Logout,
    ));
    assert_eq!(
        fallback_records.lock().expect("records").quit_session_calls,
        1
    );
    assert!(!fallback_runtime.session_quit_requested);
    assert!(
        fallback_runtime.should_quit,
        "ExecuteSessionAction(Logout) must set should_quit=true when quit_session() returns false"
    );
}

fn mount_overlays(runtime: &mut TestHost) {
    // Mount StartMenu (visible), luau-panel (visible + active popout), and luau-modal (hidden).
    let mut launcher_spec = SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID);
    launcher_spec.initially_visible = true;
    runtime
        .mount_panel(build_mock_panel(launcher_spec, "StartMenu"), None)
        .expect("mount launcher");

    let mut popout_spec = SurfaceSpec::rect(
        LUAU_PANEL_SURFACE_ID,
        PanelRole::Panel,
        SurfaceLayer::Overlay,
        LogicalRect {
            x: 1000.0,
            y: 36.0,
            width: 320.0,
            height: 240.0,
        },
    );
    popout_spec.initially_visible = true;
    runtime
        .mount_panel(build_mock_panel(popout_spec, "Popout"), None)
        .expect("mount luau-panel");
    let _ = runtime.popups.lock().expect("popups lock").request_popout(
        PopoutKind::Card(PopupCardSpec {
            owner_id: "kylver.power".to_owned(),
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            section: BarSection::Right,
            anchor_rect: LogicalRect {
                x: 1360.0,
                y: 0.0,
                width: 48.0,
                height: 30.0,
            },
            size: (320.0, 240.0),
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
}

fn mount_confirmation_modal(runtime: &mut TestHost) -> ModalCalls {
    let modal_calls: Arc<Mutex<Vec<ModalCommandRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let modal_calls_cb = Arc::clone(&modal_calls);
    let modal_spec = SurfaceSpec::rect(
        LUAU_MODAL_SURFACE_ID,
        PanelRole::Modal,
        SurfaceLayer::Overlay,
        LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1440.0,
            height: 900.0,
        },
    );
    let modal_driver = RunePanelComponent::new(
        modal_spec,
        MockPanelState {
            label: "modal".to_owned(),
            commands: Vec::new(),
            key_hits: 0,
        },
        mock_panel_view,
    )
    .expect("build modal")
    .with_on_command(move |_s, action, args, _disp| {
        modal_calls_cb
            .lock()
            .expect("modal_calls")
            .push((action.to_owned(), args.to_vec()));
        if args.first().map(String::as_str) == Some("unknown.modal") {
            return Err("unknown modal `unknown.modal`".to_owned());
        }
        Ok(serde_json::json!({ "visible": true }))
    });
    runtime
        .mount_panel(Box::new(modal_driver), None)
        .expect("mount luau-modal");

    modal_calls
}

fn failed_modal(runtime: &mut TestHost, records: &Records) {
    // 0. OpenModal returning Err must keep `luau-modal` hidden with KeyboardMode::None.
    runtime.handle_action(ShellAction::OpenModal {
        modal_id: "unknown.modal".to_owned(),
        args: serde_json::json!({}),
    });
    assert!(
        !runtime.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible(),
        "failed OpenModal must keep luau-modal hidden"
    );
    assert_eq!(
        records
            .lock()
            .expect("records")
            .keyboard_modes
            .iter()
            .rev()
            .find(|(id, _)| id == LUAU_MODAL_SURFACE_ID)
            .map(|(_, m)| *m),
        Some(KeyboardMode::None),
        "failed OpenModal must keep luau-modal at KeyboardMode::None"
    );
}

fn restore_overlays(runtime: &mut TestHost, modal_calls: &ModalCalls) {
    // Re-show StartMenu + popout for the confirmation modal test below.
    runtime.set_panel_visibility(DEFAULT_LAUNCHER_PANEL_ID, true);
    runtime.set_panel_visibility(LUAU_PANEL_SURFACE_ID, true);
    let _ = runtime.popups.lock().expect("popups lock").request_popout(
        PopoutKind::Card(PopupCardSpec {
            owner_id: "kylver.power".to_owned(),
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            section: BarSection::Right,
            anchor_rect: LogicalRect {
                x: 1360.0,
                y: 0.0,
                width: 48.0,
                height: 30.0,
            },
            size: (320.0, 240.0),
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
    modal_calls.lock().expect("modal_calls").clear();

    assert!(
        runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .driver
            .is_visible()
    );
    assert!(runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
    assert!(
        runtime
            .popups
            .lock()
            .expect("popups")
            .active_popout_owner()
            .is_some()
    );
}

fn confirm_reboot(runtime: &mut TestHost, modal_calls: &ModalCalls) {
    // 1. RequestSessionAction(Reboot, false) dismisses StartMenu + popout and opens
    // `menu.confirm` with structured JSON args.
    runtime.handle_action(ShellAction::RequestSessionAction {
        action: SessionPowerAction::Reboot,
        skip_confirm: false,
    });
    assert!(
        !runtime.panels[DEFAULT_LAUNCHER_PANEL_ID]
            .driver
            .is_visible(),
        "StartMenu must be dismissed before opening confirmation modal"
    );
    assert!(
        !runtime.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
        "active bar popout must be dismissed before opening confirmation modal"
    );
    assert!(
        runtime
            .popups
            .lock()
            .expect("popups")
            .active_popout_owner()
            .is_none(),
        "PopupCoordinator must be cleared before opening confirmation modal"
    );
    assert!(
        runtime.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible(),
        "luau-modal must become visible"
    );
    {
        let calls = modal_calls.lock().expect("modal_calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "open");
        assert_eq!(calls[0].1[0], MENU_CONFIRM_MODAL_ID);
        let parsed: serde_json::Value =
            serde_json::from_str(&calls[0].1[1]).expect("valid confirm args JSON");
        assert_eq!(parsed["mode"], serde_json::json!("confirm"));
        assert_eq!(parsed["session_action"], serde_json::json!("reboot"));
        assert_eq!(parsed["countdown_secs"], serde_json::json!(0));
        assert_eq!(parsed["default_focus"], serde_json::json!("cancel"));
    }
}

fn check_lock_and_logout(runtime: &mut TestHost, records: &Records, modal_calls: &ModalCalls) {
    // 2. RequestSessionAction(Lock, false) calls request_lock() directly without opening a modal.
    runtime.handle_action(ShellAction::RequestSessionAction {
        action: SessionPowerAction::Lock,
        skip_confirm: false,
    });
    assert_eq!(records.lock().expect("records").lock_calls, 1);
    assert_eq!(
        modal_calls.lock().expect("modal_calls").len(),
        1,
        "Lock must never open a confirmation modal"
    );

    // 3. ExecuteSessionAction(Logout) invokes quit_session() via compositor protocol.
    runtime.handle_action(ShellAction::ExecuteSessionAction(
        SessionPowerAction::Logout,
    ));
    assert_eq!(records.lock().expect("records").quit_session_calls, 1);
    assert!(runtime.session_quit_requested);

    // 4. RequestSessionAction(Logout, skip_confirm: true) bypasses confirmation modal.
    runtime.handle_action(ShellAction::RequestSessionAction {
        action: SessionPowerAction::Logout,
        skip_confirm: true,
    });
    assert_eq!(records.lock().expect("records").quit_session_calls, 2);
    assert_eq!(modal_calls.lock().expect("modal_calls").len(), 1);
}

fn check_confirmation_config(runtime: &mut TestHost, modal_calls: &ModalCalls) {
    // 5. Configuring `confirm_countdown_secs` forwards it into `menu.confirm` JSON args.
    let mut cfg_snap = (*runtime.latest_snapshot).clone();
    let _ = cfg_snap.config.extensions.set_extension_setting(
        "kylver.menu-dialog",
        "confirm_countdown_secs",
        serde_json::json!(15),
    );
    cfg_snap.slices.config += 1;
    runtime.apply_service_snapshot(Arc::new(cfg_snap));
    runtime.handle_action(ShellAction::RequestSessionAction {
        action: SessionPowerAction::Shutdown,
        skip_confirm: false,
    });
    {
        let calls = modal_calls.lock().expect("modal_calls");
        assert_eq!(calls.len(), 2);
        let parsed: serde_json::Value =
            serde_json::from_str(&calls[1].1[1]).expect("valid shutdown confirm JSON");
        assert_eq!(parsed["mode"], serde_json::json!("confirm"));
        assert_eq!(parsed["session_action"], serde_json::json!("shutdown"));
        assert_eq!(parsed["countdown_secs"], serde_json::json!(15));
        assert_eq!(parsed["default_focus"], serde_json::json!("cancel"));
    }

    // 6. Conflicting `kylver.menu-dialog.confirm_power_actions = false` with launcher `true`
    // keeps confirmation enabled until both agree (e.g. via `set_confirm_power_actions(false)`).
    let mut conflict_snap = (*runtime.latest_snapshot).clone();
    let _ = conflict_snap.config.extensions.set_extension_setting(
        "kylver.menu-dialog",
        "confirm_power_actions",
        serde_json::json!(false),
    );
    conflict_snap.slices.config += 1;
    runtime.apply_service_snapshot(Arc::new(conflict_snap));
    runtime.handle_action(ShellAction::RequestSessionAction {
        action: SessionPowerAction::Reboot,
        skip_confirm: false,
    });
    assert_eq!(
        modal_calls.lock().expect("modal_calls").len(),
        3,
        "conflicting extension confirm_power_actions=false must keep confirmation modal enabled"
    );

    let mut no_confirm_snap = (*runtime.latest_snapshot).clone();
    no_confirm_snap.config.set_confirm_power_actions(false);
    no_confirm_snap.slices.config += 1;
    runtime.apply_service_snapshot(Arc::new(no_confirm_snap));
    runtime.handle_action(ShellAction::RequestSessionAction {
        action: SessionPowerAction::Reboot,
        skip_confirm: false,
    });
    assert_eq!(
        modal_calls.lock().expect("modal_calls").len(),
        3,
        "resolved confirm_power_actions=false must bypass confirmation modal"
    );
    // Wait briefly for the spawned Tokio task to record the offline power action.
    let deadline = Instant::now() + Duration::from_secs(2);
    while runtime.hub.power().recorded_session_actions().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        runtime.hub.power().take_recorded_session_actions(),
        vec![SessionPowerAction::Reboot]
    );
}

#[test]
fn launcher_confirm_power_actions_false_bypasses_modal_without_extension_override() {
    let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
    type ModalCommandRecord = (String, Vec<String>);
    let modal_calls: Arc<Mutex<Vec<ModalCommandRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let modal_calls_cb = Arc::clone(&modal_calls);
    let modal_spec = SurfaceSpec::rect(
        LUAU_MODAL_SURFACE_ID,
        PanelRole::Modal,
        SurfaceLayer::Overlay,
        LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 420.0,
            height: 280.0,
        },
    );
    let modal_driver = RunePanelComponent::new(
        modal_spec,
        MockPanelState {
            label: "modal".to_owned(),
            commands: Vec::new(),
            key_hits: 0,
        },
        mock_panel_view,
    )
    .expect("build modal")
    .with_on_command(move |_s, action, args, _disp| {
        modal_calls_cb
            .lock()
            .expect("modal_calls")
            .push((action.to_owned(), args.to_vec()));
        Ok(serde_json::json!({ "visible": true }))
    });
    runtime
        .mount_panel(Box::new(modal_driver), None)
        .expect("mount luau-modal");

    // With default `launcher.confirm_power_actions = true` and no extension override,
    // destructive actions open `menu.confirm`.
    runtime.handle_action(ShellAction::RequestSessionAction {
        action: SessionPowerAction::Reboot,
        skip_confirm: false,
    });
    assert_eq!(modal_calls.lock().expect("modal_calls").len(), 1);

    // Setting `[launcher] confirm_power_actions = false` with no extension override must
    // bypass the confirmation modal and execute directly.
    let mut cfg_snap = (*runtime.latest_snapshot).clone();
    cfg_snap.config.launcher.confirm_power_actions = false;
    cfg_snap.slices.config += 1;
    runtime.apply_service_snapshot(Arc::new(cfg_snap));

    runtime.handle_action(ShellAction::RequestSessionAction {
        action: SessionPowerAction::Reboot,
        skip_confirm: false,
    });
    assert_eq!(
        modal_calls.lock().expect("modal_calls").len(),
        1,
        "launcher.confirm_power_actions=false must bypass confirmation modal"
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while runtime.hub.power().recorded_session_actions().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        runtime.hub.power().take_recorded_session_actions(),
        vec![SessionPowerAction::Reboot]
    );
}
