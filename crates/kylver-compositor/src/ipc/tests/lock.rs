// SPDX-License-Identifier: MIT

use super::*;

use kylver_core::{SessionLockPhase, Size};
use kylver_protocol::ipc::{BarAction, CompositorSnapshot, LauncherAction};
use smithay::reexports::wayland_server::Display;

#[test]
fn session_lock_gates_mutating_ipc_and_redacts_status() {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-lock-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::WindowMetadataChanged {
        id: win_id,
        app_id: "org.example.Secret".to_owned(),
        title: "Sensitive Document".to_owned(),
    });

    request_lock(&mut state, win_id);
    locked_status_and_layouts(&mut state);
    locked_dpms(&mut state);
    check_blocked_requests(&mut state, win_id);
    unlock(&mut state);
}

fn request_lock(state: &mut KylverState, win_id: WindowId) {
    // 1. Unlocked Status includes window summaries and reports locked == false.
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(unlocked_data),
        ..
    }) = handle_request(state, ControlRequest::Status)
    else {
        panic!("expected Ok Status when unlocked");
    };
    let unlocked_snap: CompositorSnapshot =
        serde_json::from_value(unlocked_data).expect("decode unlocked snapshot");
    assert!(!unlocked_snap.locked);
    assert!(unlocked_snap.dpms_on);
    assert_eq!(unlocked_snap.windows.len(), 1);
    assert_eq!(unlocked_snap.focused_window_id, Some(win_id.0));

    // 2. Request Lock via IPC -> transitions to Locking.
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(lock_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Lock {
            action: LockAction::Lock,
        },
    )
    else {
        panic!("expected Ok Lock response");
    };
    assert_eq!(lock_data["locked"], json!(true));
    assert_eq!(lock_data["phase"], json!("locking"));
    assert_eq!(lock_data["secure"], json!(false));
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
}

fn locked_status_and_layouts(state: &mut KylverState) {
    // 3. Ping, redacted Status, Lock::{Status, Wake}, and Dpms::{Off, On, Toggle, Status} remain allowed.
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, .. }) =
        handle_request(state, ControlRequest::Ping)
    else {
        panic!("Ping must remain allowed while locked");
    };
    assert_eq!(message.as_deref(), Some("pong"));

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(locked_status_data),
        ..
    }) = handle_request(state, ControlRequest::Status)
    else {
        panic!("Status must remain allowed while locked");
    };
    let locked_snap: CompositorSnapshot =
        serde_json::from_value(locked_status_data).expect("decode locked snapshot");
    assert!(locked_snap.locked);
    assert_eq!(
        locked_snap.blocking_modal,
        Some(kylver_protocol::ipc::SceneTarget::Protected)
    );
    assert_eq!(locked_snap.keyboard_owner, None);
    assert_eq!(locked_snap.pointer_target, None);
    assert!(!locked_snap.settling);
    assert!(
        locked_snap.windows.is_empty(),
        "locked Status must redact windows list"
    );
    assert!(locked_snap.focused_window_id.is_none());
    assert!(locked_snap.overview.is_none());
    assert!(
        locked_snap.input.devices.is_empty(),
        "locked Status must redact connected input devices"
    );
    assert!(
        state.public_compositor_snapshot().input.devices.is_empty(),
        "public_compositor_snapshot must redact connected input devices while locked"
    );

    // Safe keyboard layout query/switch commands remain allowed while locked so users can pick
    // their XKB layout when entering their lock password.
    for allowed_input_cmd in [
        InputCommand::LayoutGet,
        InputCommand::LayoutNext,
        InputCommand::LayoutPrev,
        InputCommand::LayoutSet {
            target: "0".to_owned(),
        },
    ] {
        let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
            state,
            ControlRequest::Input {
                command: allowed_input_cmd.clone(),
            },
        ) else {
            panic!("{allowed_input_cmd:?} must remain allowed while locked");
        };
    }

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(lock_status_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Lock {
            action: LockAction::Status,
        },
    )
    else {
        panic!("Lock::Status must remain allowed while locked");
    };
    assert_eq!(lock_status_data["locked"], json!(true));
    assert_eq!(lock_status_data["phase"], json!("locking"));
    assert_eq!(lock_status_data["secure"], json!(false));
}

fn locked_dpms(state: &mut KylverState) {
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(dpms_off),
        ..
    }) = handle_request(
        state,
        ControlRequest::Dpms {
            action: DpmsAction::Off,
            output: None,
        },
    )
    else {
        panic!("Dpms::Off must remain allowed while locked");
    };
    assert_eq!(dpms_off["dpms_on"], json!(false));
    assert!(!state.core.is_dpms_on());

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(wake_data),
        ..
    }) = handle_request(
        state,
        ControlRequest::Lock {
            action: LockAction::Wake,
        },
    )
    else {
        panic!("Lock::Wake must remain allowed while locked");
    };
    assert_eq!(wake_data["dpms_on"], json!(true));
    assert_eq!(wake_data["locked"], json!(true));
    assert!(state.core.is_dpms_on());

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(dpms_toggle),
        ..
    }) = handle_request(
        state,
        ControlRequest::Dpms {
            action: DpmsAction::Toggle,
            output: Some("DP-1".to_owned()),
        },
    )
    else {
        panic!("Dpms::Toggle must remain allowed while locked");
    };
    assert_eq!(dpms_toggle["dpms_on"], json!(false));
    assert_eq!(dpms_toggle["output"], json!("DP-1"));

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(dpms_on),
        ..
    }) = handle_request(
        state,
        ControlRequest::Dpms {
            action: DpmsAction::On,
            output: None,
        },
    )
    else {
        panic!("Dpms::On must remain allowed while locked");
    };
    assert_eq!(dpms_on["dpms_on"], json!(true));
}

fn check_blocked_requests(state: &mut KylverState, win_id: WindowId) {
    // 4. Every non-allowlisted request is rejected with "session is locked" in both Locking
    //    and LockedCrashed phases.
    for phase_transition in [None, Some(Action::SessionLockCrashed)] {
        if let Some(act) = phase_transition {
            state.dispatch(act);
            assert_eq!(
                state.core.session_lock_phase(),
                SessionLockPhase::LockedCrashed
            );
        }
        let mut blocked_requests = desktop_requests();
        blocked_requests.extend(window_requests(win_id));
        blocked_requests.extend(input_requests());
        blocked_requests.push(ControlRequest::Quit);
        for req in blocked_requests {
            let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
                handle_request(state, req)
            else {
                panic!("expected session-locked Err response while locked");
            };
            assert_eq!(message, "session is locked");
        }
    }
}

fn unlock(state: &mut KylverState) {
    // 5. Unlock restores normal IPC and unredacted Status.
    state.dispatch(Action::SessionUnlocked);
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(restored_data),
        ..
    }) = handle_request(state, ControlRequest::Status)
    else {
        panic!("expected Ok Status after unlock");
    };
    let restored_snap: CompositorSnapshot =
        serde_json::from_value(restored_data).expect("decode restored snapshot");
    assert!(!restored_snap.locked);
    assert_eq!(restored_snap.windows.len(), 1);
}

fn window_requests(win_id: WindowId) -> Vec<ControlRequest> {
    vec![
        ControlRequest::WindowList,
        ControlRequest::WindowFocus { id: win_id.0 },
        ControlRequest::WindowClose { id: Some(win_id.0) },
        ControlRequest::WindowToggleFloat { id: Some(win_id.0) },
        ControlRequest::MinimizeWindow { id: None },
        ControlRequest::RestoreWindow { id: Some(win_id.0) },
        ControlRequest::UnstashWindow { id: Some(win_id.0) },
    ]
}

fn desktop_requests() -> Vec<ControlRequest> {
    vec![
        ControlRequest::SwitchWorkspace {
            id: 2,
            output: None,
        },
        ControlRequest::LayoutList,
        ControlRequest::LayoutReload,
        ControlRequest::LayoutGet { output: None },
        ControlRequest::LayoutSet {
            id: "kylver.master".to_owned(),
            output: None,
        },
        ControlRequest::LayoutCycle { output: None },
        ControlRequest::LayoutCommand {
            command: "swap".to_owned(),
            args: BTreeMap::new(),
            output: None,
        },
        ControlRequest::Overview {
            action: OverviewAction::Toggle,
        },
        ControlRequest::Theme {
            command: ThemeCommand::Get,
        },
        ControlRequest::Decoration {
            command: DecorationCommand::Get,
        },
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Get,
        },
        ControlRequest::Monitor {
            command: MonitorCommand::List,
        },
        ControlRequest::Launcher {
            action: LauncherAction::Toggle,
            route: None,
            item_id: None,
        },
        ControlRequest::Bar {
            action: BarAction::Toggle,
        },
        ControlRequest::ShellList,
        ControlRequest::ShellShow {
            id: "bar".to_owned(),
        },
        ControlRequest::ShellHide {
            id: "bar".to_owned(),
        },
        ControlRequest::ShellToggle {
            id: "bar".to_owned(),
        },
        ControlRequest::ShellDispatch {
            target: "bar".to_owned(),
            action: "ping".to_owned(),
            args: Vec::new(),
        },
        ControlRequest::ShellReload,
        ControlRequest::ShellRestart { wait: true },
        ControlRequest::Settings { page: None },
        ControlRequest::WorkflowReload,
        ControlRequest::Capture {
            action: CaptureAction::Status,
        },
        ControlRequest::NightLight {
            command: NightLightCommand::Get,
        },
    ]
}

fn input_requests() -> Vec<ControlRequest> {
    vec![
        ControlRequest::Input {
            command: InputCommand::Status,
        },
        ControlRequest::Input {
            command: InputCommand::Devices,
        },
        ControlRequest::Input {
            command: InputCommand::Reload,
        },
        ControlRequest::Input {
            command: InputCommand::KeyboardSet {
                layout: Some("us".to_owned()),
                variant: None,
                model: None,
                options: None,
                repeat_delay: None,
                repeat_rate: None,
            },
        },
        ControlRequest::Input {
            command: InputCommand::TouchpadSet {
                tap: Some(false),
                tap_button_map: None,
                natural_scroll: None,
                click_method: None,
                scroll_method: None,
                dwt: None,
                accel_speed: None,
                accel_profile: None,
                middle_emulation: None,
                left_handed: None,
                scroll_factor: None,
            },
        },
        ControlRequest::Input {
            command: InputCommand::PointerSet {
                accel_speed: Some(0.0),
                accel_profile: None,
                natural_scroll: None,
                left_handed: None,
                middle_emulation: None,
                scroll_factor: None,
            },
        },
        ControlRequest::Input {
            command: InputCommand::CursorSet {
                theme: Some("Adwaita".to_owned()),
                size: None,
            },
        },
    ]
}
