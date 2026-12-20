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

mod lifecycle_and_transforms {
    use std::{io::Read as _, os::unix::net::UnixStream, sync::Arc};

    use kylver_core::{Action, OutputId, Rect, WindowId};
    use kylver_gpu::{CaptureCropRect, OutputTransform};
    use kylver_protocol::{
        ipc::{
            CaptureAction, CaptureAudioMode, CaptureEventPayload, CaptureTarget,
            CompositorSnapshot, OutputSummary,
        },
        wayland::client::kylver_shell_manager_v1::{self, KylverShellManagerV1 as ClientShellMgr},
    };
    use kylver_tokens::hdr::RecordingColorMode;
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{Connection, Dispatch, QueueHandle, protocol::wl_registry};

    use super::setup_two_output_hidpi_state;
    use crate::{
        backend::scene::OutputRenderTargetSpec,
        capture::tests::TestClient,
        image_capture::{ResolvedTargetGeometry, unrotated_window_render_target},
        state::{ClientState, KylverState},
    };

    #[derive(Default)]
    struct ShellProbe {
        manager: Option<ClientShellMgr>,
        capture_events: Vec<CaptureEventPayload>,
        snapshots: Vec<CompositorSnapshot>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for ShellProbe {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "kylver_shell_manager_v1"
            {
                state.manager = Some(reg.bind(name, version.min(7), qh, ()));
            }
        }
    }

    impl Dispatch<ClientShellMgr, ()> for ShellProbe {
        fn event(
            state: &mut Self,
            _: &ClientShellMgr,
            event: kylver_shell_manager_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                kylver_shell_manager_v1::Event::CaptureEvent { event_json } => {
                    if let Ok(ev) = serde_json::from_str::<CaptureEventPayload>(&event_json) {
                        state.capture_events.push(ev);
                    }
                }
                kylver_shell_manager_v1::Event::StateSnapshot { json_payload } => {
                    if let Ok(snap) = serde_json::from_str::<CompositorSnapshot>(&json_payload) {
                        state.snapshots.push(snap);
                    }
                }
                kylver_shell_manager_v1::Event::StateSnapshotFd { memfd, byte_size } => {
                    let mut buf = Vec::with_capacity(byte_size as usize);
                    if std::fs::File::from(memfd)
                        .take(u64::from(byte_size))
                        .read_to_end(&mut buf)
                        .is_ok()
                        && let Ok(snap) = serde_json::from_slice::<CompositorSnapshot>(&buf)
                    {
                        state.snapshots.push(snap);
                    }
                }
                _ => {}
            }
        }
    }

    fn attach_shell_probe(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> TestClient<ShellProbe> {
        let (srv_sock, cli_sock) = UnixStream::pair().expect("socketpair");
        display
            .handle()
            .insert_client(srv_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let conn = Connection::from_socket(cli_sock).expect("shell conn");
        let mut client = TestClient::<ShellProbe>::new(conn);
        client.pump(display, state, 4);
        assert!(client.data.manager.is_some(), "shell manager must bind");
        client.data.capture_events.clear();
        client.data.snapshots.clear();
        client
    }

    fn add_floating_window(state: &mut KylverState, output: OutputId, rect: Rect) -> WindowId {
        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAddedOnWorkspace {
            id: win_id,
            workspace: 2,
        });
        state.dispatch(Action::MoveWindowToOutput {
            window: win_id,
            output,
        });
        state.dispatch(Action::SetFloatingRect { id: win_id, rect });
        for _ in 0..120 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        win_id
    }

    fn start_window_recording(state: &mut KylverState, win_id: WindowId, name: &str) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(name).to_string_lossy().into_owned();
        state
            .execute_capture_action(CaptureAction::RecordStart {
                target: CaptureTarget::Window { id: win_id.0 },
                include_cursor: false,
                audio: CaptureAudioMode::None,
                fps: 60,
                save_path: Some(path),
            })
            .expect("start window recording");
    }

    #[test]
    fn unrotated_window_render_target_normalizes_all_transforms() {
        let cases = [
            (OutputTransform::Normal, (480, 320), (240.0, 160.0)),
            (OutputTransform::Rotate90, (320, 480), (240.0, 160.0)),
            (OutputTransform::Rotate180, (480, 320), (240.0, 160.0)),
            (OutputTransform::Rotate270, (320, 480), (240.0, 160.0)),
            (OutputTransform::Flipped, (480, 320), (240.0, 160.0)),
            (OutputTransform::Flipped90, (320, 480), (240.0, 160.0)),
            (OutputTransform::Flipped180, (480, 320), (240.0, 160.0)),
            (OutputTransform::Flipped270, (320, 480), (240.0, 160.0)),
        ];
        let local_rect = Rect::new(20.0, 30.0, 100.0, 60.0);
        for (transform, phys_size, (log_w, log_h)) in cases {
            let logical_rect = Rect::new(0.0, 0.0, log_w, log_h);
            let geom = ResolvedTargetGeometry {
                output_id: OutputId(1),
                output_logical_rect: logical_rect,
                local_logical_rect: local_rect,
                target_spec: OutputRenderTargetSpec {
                    output_id: OutputId(1),
                    logical_rect,
                    physical_size: phys_size,
                    scale: 2.0,
                    transform,
                    mirror_source: None,
                    color_matrix: None,
                    target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
                    hdr_swap_rb: false,
                },
                crop: CaptureCropRect::new(0, 0, 1, 1),
                only_window: Some(WindowId(1)),
                output_is_hdr: false,
            };
            let (spec, crop) = unrotated_window_render_target(&geom);
            assert_eq!(spec.transform, OutputTransform::Normal, "{transform:?}");
            assert_eq!(spec.physical_size, (480, 320), "{transform:?}");
            assert_eq!(
                (crop.x, crop.y, crop.width, crop.height),
                (40, 60, 200, 120),
                "{transform:?}"
            );
        }
    }

    #[test]
    fn window_recording_skips_when_stashed_and_stops_on_window_removal() {
        let (mut display, mut state, out2) = setup_two_output_hidpi_state();
        let mut shell = attach_shell_probe(&mut display, &mut state);
        let win_id = add_floating_window(&mut state, out2, Rect::new(2020.0, 50.0, 200.0, 150.0));
        start_window_recording(&mut state, win_id, "stash-close.mp4");
        shell.pump(&mut display, &mut state, 4);
        shell.data.capture_events.clear();
        shell.data.snapshots.clear();

        // Stashing skips frames without stopping the active recording.
        state.dispatch(Action::StashWindow(win_id));
        assert!(!state.process_recording_step_for_test());
        assert!(state.capture.is_recording());
        shell.pump(&mut display, &mut state, 4);
        assert!(
            !shell
                .data
                .capture_events
                .iter()
                .any(|e| matches!(e, CaptureEventPayload::RecordingStopped { .. }))
        );

        // Removing via dispatch(Action::WindowRemoved) stops cleanly and notifies shell.
        state.dispatch(Action::WindowRemoved { id: win_id });
        assert!(!state.capture.is_recording());
        shell.pump(&mut display, &mut state, 4);
        assert!(
            shell
                .data
                .capture_events
                .iter()
                .any(|e| matches!(e, CaptureEventPayload::RecordingStopped { .. }))
        );
        assert_eq!(
            shell.data.snapshots.last().map(|s| s.capture.recording),
            Some(false)
        );

        // Defensive fallback: window vanishes from core without dispatch(WindowRemoved).
        let win_id2 = add_floating_window(&mut state, out2, Rect::new(2020.0, 50.0, 200.0, 150.0));
        start_window_recording(&mut state, win_id2, "vanished.mp4");
        shell.pump(&mut display, &mut state, 4);
        shell.data.capture_events.clear();
        shell.data.snapshots.clear();

        let _ = kylver_core::reduce_with_layout(
            &mut state.core,
            Action::WindowRemoved { id: win_id2 },
            None,
        );
        assert!(state.capture.is_recording());
        assert!(!state.process_recording_step_for_test());
        assert!(!state.capture.is_recording());
        shell.pump(&mut display, &mut state, 4);
        assert!(
            shell
                .data
                .capture_events
                .iter()
                .any(|e| matches!(e, CaptureEventPayload::RecordingStopped { .. }))
        );
        assert_eq!(
            shell.data.snapshots.last().map(|s| s.capture.recording),
            Some(false)
        );
    }

    #[test]
    fn window_recording_smaller_output_skips_without_mutating_target_or_region() {
        let (mut display, mut state, out2) = setup_two_output_hidpi_state();
        let small_out = state.add_output(OutputSummary {
            name: "DP-SMALL".to_owned(),
            width: 320,
            height: 240,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 5760,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        });
        let win_id = add_floating_window(&mut state, out2, Rect::new(2020.0, 50.0, 400.0, 300.0));
        start_window_recording(&mut state, win_id, "smaller-out.mp4");
        let mut shell = attach_shell_probe(&mut display, &mut state);

        let before = state
            .capture
            .active_recording_meta_for_test()
            .expect("recording meta before move");
        assert_eq!(before.0, out2);
        assert_eq!(before.1, [100, 50, 400, 300]);
        assert_eq!((before.2, before.3), (800, 600));

        // Move window onto DP-SMALL (320x240 < 800x600 pipe) and settle without firing dispatch
        // snapshots during the step check.
        state.dispatch(Action::MoveWindowToOutput {
            window: win_id,
            output: small_out,
        });
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(5770.0, 20.0, 200.0, 150.0),
        });
        for _ in 0..120 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        shell.pump(&mut display, &mut state, 4);
        shell.data.snapshots.clear();

        assert!(!state.process_recording_step_for_test());
        shell.pump(&mut display, &mut state, 4);
        let after_skip = state
            .capture
            .active_recording_meta_for_test()
            .expect("recording meta after skip");
        assert_eq!(after_skip.0, out2);
        assert_eq!(after_skip.1, [100, 50, 400, 300]);
        assert!(
            shell.data.snapshots.is_empty(),
            "skipped frame must not push a snapshot"
        );

        // Move window back to DP-2 at a new location; target/region update and snapshot pushes.
        state.dispatch(Action::MoveWindowToOutput {
            window: win_id,
            output: out2,
        });
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(2120.0, 90.0, 400.0, 300.0),
        });
        for _ in 0..120 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        shell.pump(&mut display, &mut state, 4);
        shell.data.snapshots.clear();

        assert!(state.process_recording_step_for_test());
        shell.pump(&mut display, &mut state, 4);
        let after_move = state
            .capture
            .active_recording_meta_for_test()
            .expect("recording meta after fitting move");
        assert_eq!(after_move.0, out2);
        assert_eq!(after_move.1, [200, 90, 400, 300]);
        let snap = shell
            .data
            .snapshots
            .last()
            .expect("fitting move must push updated capture-hud snapshot");
        assert!(snap.capture.recording);
        assert_eq!(snap.capture.region, Some([200, 90, 400, 300]));

        let _ = state.execute_capture_action(CaptureAction::RecordStop);
    }

    #[test]
    fn window_recording_hdr_to_sdr_move_finalizes_with_distinct_message() {
        let (mut display, mut state, out2) = setup_two_output_hidpi_state();
        let out1 = state.core.focused_output();
        let _ = state
            .hdr_store
            .update_capture(&kylver_tokens::hdr::CaptureHdrPatch {
                recording_color_mode: Some(RecordingColorMode::Hdr10),
                ..kylver_tokens::hdr::CaptureHdrPatch::default()
            })
            .expect("set HDR10 recording mode");
        let win_id = add_floating_window(&mut state, out2, Rect::new(2020.0, 50.0, 400.0, 300.0));
        start_window_recording(&mut state, win_id, "hdr-move.mp4");
        let (_, _, _, _, is_hdr10) = state
            .capture
            .active_recording_meta_for_test()
            .expect("active recording meta");
        assert!(is_hdr10);
        let mut shell = attach_shell_probe(&mut display, &mut state);

        // Move window from HDR DP-2 to SDR DP-1 while DP-2 remains HDR.
        state.dispatch(Action::MoveWindowToOutput {
            window: win_id,
            output: out1,
        });
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(100.0, 50.0, 400.0, 300.0),
        });
        for _ in 0..120 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        shell.pump(&mut display, &mut state, 4);
        shell.data.capture_events.clear();
        shell.data.snapshots.clear();

        assert!(!state.process_recording_step_for_test());
        assert!(!state.capture.is_recording());
        shell.pump(&mut display, &mut state, 4);
        assert!(
            shell
                .data
                .capture_events
                .iter()
                .any(|e| matches!(e, CaptureEventPayload::RecordingStopped { .. }))
        );
        assert_eq!(
            shell.data.snapshots.last().map(|s| s.capture.recording),
            Some(false)
        );
        let completions = state.drain_capture_completions();
        assert!(completions.iter().any(|ev| matches!(
            ev,
            CaptureEventPayload::Error { message }
                if message.contains("moved to an SDR output")
                    && !message.contains("turned off")
        )));
    }
}
