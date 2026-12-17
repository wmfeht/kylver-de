// SPDX-License-Identifier: MIT

use super::*;

type ModalCommandRecord = (String, Vec<String>);
type ModalCalls = Arc<Mutex<Vec<ModalCommandRecord>>>;
#[test]
fn host_runtime_hardware_shell_commands_suppress_seq0_reply_and_drain_session_actions() {
    use kylver_services::{AudioDevice, PipeWireSnapshot};

    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    runtime.hub.pipewire().set_snapshot(PipeWireSnapshot {
        available: true,
        sinks: vec![AudioDevice {
            id: 11,
            name: "alsa_output.test".to_owned(),
            description: "Speakers".to_owned(),
            volume: 0.50,
            volume_pct: 50,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }],
        default_sink_id: Some(11),
        ..PipeWireSnapshot::default()
    });
    runtime.hub.sync_service_snapshots();

    // Mount a mock `luau-modal` surface that captures `(action, args)` passed to `on_command`.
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
        Ok(serde_json::json!({ "visible": true }))
    });
    runtime
        .mount_panel(Box::new(modal_driver), None)
        .expect("mount luau-modal");

    check_audio_replies(&mut runtime, &records);
    check_hardware_session(&mut runtime, &records, &modal_calls);
}

fn check_audio_replies(runtime: &mut TestHost, records: &Records) {
    // 1. Fire-and-forget seq=0 hardware audio step updates PipeWire with ZERO shell_reply.
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 0,
        target: "audio".to_owned(),
        action: "volume-step".to_owned(),
        args_json: "[5]".to_owned(),
    });
    runtime.process_wayland_events();
    assert_eq!(
        runtime
            .hub
            .snapshot()
            .pipewire
            .default_sink()
            .map(|s| s.volume_pct),
        Some(55)
    );
    assert!(
        records.lock().expect("records").shell_replies.is_empty(),
        "seq=0 fire-and-forget hardware command must not send shell_reply"
    );

    // 2. Non-zero seq=42 sends full JSON shell_reply while mutating PipeWire.
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 42,
        target: "audio".to_owned(),
        action: "volume-step".to_owned(),
        args_json: "[5]".to_owned(),
    });
    runtime.process_wayland_events();
    assert_eq!(
        runtime
            .hub
            .snapshot()
            .pipewire
            .default_sink()
            .map(|s| s.volume_pct),
        Some(60)
    );
    {
        let rec = records.lock().expect("records");
        assert_eq!(rec.shell_replies.len(), 1);
        assert_eq!(rec.shell_replies[0].0, 42);
        assert!(rec.shell_replies[0].1);
        let parsed: serde_json::Value =
            serde_json::from_str(&rec.shell_replies[0].2).expect("valid json reply");
        assert_eq!(parsed["volume_pct"], serde_json::json!(60));
    }
}

fn check_hardware_session(runtime: &mut TestHost, records: &Records, modal_calls: &ModalCalls) {
    // 2b. Non-zero seq=99 with invalid hardware args emits shell_reply(99, false, {"error": ...}).
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 99,
        target: "audio".to_owned(),
        action: "volume-step".to_owned(),
        args_json: r#"["NaN"]"#.to_owned(),
    });
    runtime.process_wayland_events();
    {
        let rec = records.lock().expect("records");
        let last = rec.shell_replies.last().expect("error reply");
        assert_eq!(last.0, 99);
        assert!(!last.1);
        let parsed: serde_json::Value = serde_json::from_str(&last.2).expect("valid error json");
        assert!(
            parsed["error"].as_str().is_some_and(|e| !e.is_empty()),
            "invalid hardware command must return non-empty error payload, got {parsed}"
        );
    }

    // 3. seq=0 `session` `logout` drains its enqueued RequestSessionAction immediately on the
    // same turn and opens `menu.confirm` with structured JSON args (with ZERO shell_reply).
    records.lock().expect("records").shell_replies.clear();
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 0,
        target: "session".to_owned(),
        action: "logout".to_owned(),
        args_json: "[]".to_owned(),
    });
    runtime.process_wayland_events();
    assert!(
        records.lock().expect("records").shell_replies.is_empty(),
        "seq=0 session logout must not emit shell_reply"
    );
    assert!(
        runtime.panels[LUAU_MODAL_SURFACE_ID].driver.is_visible(),
        "luau-modal must be shown immediately on same turn"
    );
    {
        let calls = modal_calls.lock().expect("modal_calls");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "open");
        assert_eq!(calls[0].1.len(), 2);
        assert_eq!(calls[0].1[0], MENU_CONFIRM_MODAL_ID);
        let modal_args: serde_json::Value =
            serde_json::from_str(&calls[0].1[1]).expect("valid modal args JSON");
        assert_eq!(modal_args["mode"], serde_json::json!("confirm"));
        assert_eq!(modal_args["session_action"], serde_json::json!("logout"));
        assert_eq!(modal_args["countdown_secs"], serde_json::json!(0));
    }

    // 4. seq=0 `session` `lock` drains RequestLock immediately and calls request_lock().
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 0,
        target: "session".to_owned(),
        action: "lock".to_owned(),
        args_json: "[]".to_owned(),
    });
    runtime.process_wayland_events();
    assert_eq!(records.lock().expect("records").lock_calls, 1);
    assert!(records.lock().expect("records").shell_replies.is_empty());
}
