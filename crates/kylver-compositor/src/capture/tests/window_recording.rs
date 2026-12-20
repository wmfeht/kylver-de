// SPDX-License-Identifier: MIT

use kylver_core::{Action, Rect, Size};
use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureTarget, OutputSummary};
use kylver_tokens::hdr::RecordingColorMode;
use smithay::reexports::wayland_server::Display;

use crate::state::KylverState;

fn setup_two_output_hidpi_state() -> (Display<KylverState>, KylverState, kylver_core::OutputId) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-window-rec-test".to_owned(),
        Size::new(1920, 1080),
        true,
        None,
        None,
        None,
    )
    .expect("state");
    state.headless_mode = true;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 60_000,
        scale_120: 240,
        x: 1920,
        y: 0,
        enabled: true,
        hdr_enabled: true,
        ..OutputSummary::default()
    });
    if let Some(out) = state.outputs.get_mut(out2) {
        out.info.hdr_enabled = true;
    }
    (display, state, out2)
}

#[test]
fn window_recording_on_secondary_hidpi_hdr_output_uses_owning_output_and_physical_dims() {
    let (_display, mut state, out2) = setup_two_output_hidpi_state();
    let _ = state
        .hdr_store
        .update_capture(&kylver_tokens::hdr::CaptureHdrPatch {
            recording_color_mode: Some(RecordingColorMode::Hdr10),
            ..kylver_tokens::hdr::CaptureHdrPatch::default()
        })
        .expect("set HDR10 recording mode");
    let out1 = state.core.focused_output();
    assert_ne!(out1, out2);

    // Move window onto DP-2 (logical origin 1920, 0; scale 2x; physical 3840x2160).
    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAddedOnWorkspace {
        id: win_id,
        workspace: 2,
    });
    state.dispatch(Action::MoveWindowToOutput {
        window: win_id,
        output: out2,
    });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(2020.0, 50.0, 400.0, 300.0),
    });
    for _ in 0..120 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
    // Keep DP-1 focused (SDR 1x) while starting recording on the window residing on DP-2 (HDR 2x).
    state.dispatch(Action::FocusOutput { id: out1 });
    assert_eq!(state.core.focused_output(), out1);

    let dir = tempfile::tempdir().expect("tempdir");
    let rec_path = dir
        .path()
        .join("win-dp2.mp4")
        .to_string_lossy()
        .into_owned();
    state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Window { id: win_id.0 },
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 60,
            save_path: Some(rec_path),
        })
        .expect("window recording on secondary HiDPI output must succeed");

    let (target_oid, region, width, height, is_hdr10) = state
        .capture
        .active_recording_meta_for_test()
        .expect("active recording metadata");
    assert_eq!(target_oid, out2);
    assert_eq!(region, [100, 50, 400, 300]);
    assert_eq!((width, height), (800, 600));
    assert!(
        is_hdr10,
        "HDR10 policy must be resolved from the window's output (DP-2), not focused DP-1"
    );

    let stop_res = state
        .execute_capture_action(CaptureAction::RecordStop)
        .expect("stop recording");
    assert!(stop_res.contains("Recording stopped"));

    // RecordToggle must also resolve the secondary output window target when idle.
    let toggle_msg = state
        .execute_capture_action(CaptureAction::RecordToggle {
            target: CaptureTarget::Window { id: win_id.0 },
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 30,
        })
        .expect("window record-toggle on secondary HiDPI output must succeed");
    assert_eq!(
        state
            .capture
            .active_recording_meta_for_test()
            .map(|(oid, _, w, h, _)| (oid, w, h)),
        Some((out2, 800, 600))
    );
    let _ = state.execute_capture_action(CaptureAction::RecordStop);
    if let Some(toggle_path) = toggle_msg.rsplit_once(": ").map(|(_, p)| p) {
        let _ = std::fs::remove_file(toggle_path);
    }
}

#[test]
fn window_recording_rejects_stashed_and_missing_windows() {
    let (_display, mut state, out2) = setup_two_output_hidpi_state();
    let dir = tempfile::tempdir().expect("tempdir");
    let rec_path = dir.path().join("reject.mp4").to_string_lossy().into_owned();
    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAddedOnWorkspace {
        id: win_id,
        workspace: 2,
    });
    state.dispatch(Action::MoveWindowToOutput {
        window: win_id,
        output: out2,
    });
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(2020.0, 50.0, 200.0, 150.0),
    });
    state.dispatch(Action::StashWindow(win_id));
    let err = state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Window { id: win_id.0 },
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 30,
            save_path: Some(rec_path.clone()),
        })
        .expect_err("stashed window must be rejected");
    assert!(err.contains("stashed"), "unexpected error: {err}");

    let missing_err = state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Window { id: 999_999 },
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 30,
            save_path: Some(rec_path),
        })
        .expect_err("missing window must be rejected");
    assert!(
        missing_err.contains("not found"),
        "unexpected error: {missing_err}"
    );
}
