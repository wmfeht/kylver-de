// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn parses_shell_command_args_variants() {
    assert!(parse_command_args("").is_empty());
    assert!(parse_command_args("null").is_empty());
    assert_eq!(parse_command_args(r#"["a", "b"]"#), vec!["a", "b"]);
    assert_eq!(parse_command_args(r#""apps""#), vec!["apps"]);
    assert_eq!(parse_command_args("raw-arg"), vec!["raw-arg"]);
}

#[test]
fn shell_host_builder_wires_dispatcher_and_anchors_without_wayland() {
    let hub = ServiceHub::offline();
    let host = ShellHost::new(hub)
        .with_cutouts(DisplayCutouts::empty())
        .with_launcher_panel_id("launcher");
    assert!(host.bar_anchors().is_empty());
    let dispatcher = host.dispatcher();
    dispatcher.dispatch(ShellAction::CycleLayout);
    dispatcher.dispatch(ShellAction::Quit);
    let rx = host.action_rx.expect("action channel present");
    assert_eq!(rx.try_recv().expect("action 1"), ShellAction::CycleLayout);
    assert_eq!(rx.try_recv().expect("action 2"), ShellAction::Quit);
}

#[test]
fn host_runtime_handles_shell_command_gpu_reset_and_frame_done_hide_show_without_deadlock() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let mut launcher_spec = SurfaceSpec::launcher("launcher");
    launcher_spec.initially_visible = true;
    host.mount_panel(build_mock_panel(launcher_spec, "Launcher Initial"), None)
        .expect("mount launcher");

    // 1. Initial frame commit sets in_flight_seq = Some(1).
    host.commit_pending_frames();
    assert_eq!(records.lock().expect("lock").commits.len(), 1);
    let first_seq = records.lock().expect("lock").commits[0].1.frame_seq;
    assert_eq!(first_seq, 1);

    // Stale frame_done for an unrelated seq must NOT unblock commits.
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: "launcher".to_owned(),
        surface_id: None,
        slot_idx: 0,
        frame_seq: 999,
    });
    host.process_wayland_events();
    assert_eq!(host.panels["launcher"].in_flight_seq, Some(1));

    // Matching frame_done clears in_flight_seq cleanly.
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: "launcher".to_owned(),
        surface_id: None,
        slot_idx: 0,
        frame_seq: 1,
    });
    host.process_wayland_events();
    assert_eq!(host.panels["launcher"].in_flight_seq, None);

    check_command_replies(&mut host, &records);
    // 3. Commit frame 2 (leaves in_flight_seq = Some(2)), then hide + show WITHOUT frame_done:
    // must clear in_flight_seq so frame 3 commits immediately without deadlock!
    host.commit_pending_frames();
    assert_eq!(records.lock().expect("lock").commits.len(), 2);
    assert!(host.panels["launcher"].in_flight_seq.is_some());

    host.set_panel_visibility("launcher", false);
    assert_eq!(host.panels["launcher"].in_flight_seq, None);
    host.set_panel_visibility("launcher", true);
    host.commit_pending_frames();
    assert_eq!(
        records.lock().expect("lock").commits.len(),
        3,
        "re-showing a panel hidden while a frame was in flight must not deadlock"
    );

    // 4. gpu_reset clears in_flight_seq and forces a full 0..max_seen_row atlas resync.
    host.wayland.push_event(WaylandEvent::GpuReset);
    host.process_wayland_events();
    assert_eq!(host.panels["launcher"].in_flight_seq, None);
    host.commit_pending_frames();
    let commits = records.lock().expect("lock").commits.clone();
    assert_eq!(commits.len(), 4);
    assert_eq!(commits[3].1.atlas_dirty_y_start, 0);
    assert!(
        commits[3].1.atlas_dirty_y_end > 0,
        "gpu_reset must upload full R8 atlas rows 0..max_seen_row"
    );
}

#[test]
fn host_runtime_output_lifecycle_deduplicates_bars_and_clears_repeat_on_remove_or_hide() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let dp1 = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 120_000);

    // Duplicate Added events for the same output global must only mount one bar.
    host.wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(
            dp1.clone(),
        )));
    host.wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(
            dp1.clone(),
        )));
    host.process_wayland_events();
    assert_eq!(host.panels.len(), 1);
    assert_eq!(records.lock().expect("lock").created_panels.len(), 1);

    record_bar_anchor(&host);
    let surface_key = host.panels["bar:DP-1"].wayland.surface_key();
    host.handle_keyboard_key(
        surface_key.clone(),
        KeyInput {
            raw_keycode: 30,
            event: KeyEvent::from(Key::Text("a".to_owned())),
            pressed: true,
            repeats: true,
        },
    );
    assert!(host.held_repeat.is_some());

    // Hiding the panel clears its held repeat timer immediately.
    host.set_panel_visibility("bar:DP-1", false);
    assert!(host.held_repeat.is_none());

    // Re-show and update output resolution -> bar geometry updates cleanly.
    host.set_panel_visibility("bar:DP-1", true);
    let dp1_4k = OutputInfo::new(7, "DP-1", 2560.0, 1440.0, 1.5, 144_000);
    host.wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Updated(
            dp1_4k,
        )));
    host.process_wayland_events();
    assert_eq!(host.panels["bar:DP-1"].logical_size, (2560.0, 30.0));

    // Re-arm held repeat, then unplug DP-1 -> panel destroyed, anchors cleared, repeat cleared.
    host.handle_keyboard_key(
        surface_key,
        KeyInput {
            raw_keycode: 30,
            event: KeyEvent::from(Key::Text("a".to_owned())),
            pressed: true,
            repeats: true,
        },
    );
    assert!(host.held_repeat.is_some());
    host.wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Removed {
            global_name: 7,
            connector_name: "DP-1".to_owned(),
        }));
    host.process_wayland_events();
    assert!(host.panels.is_empty());
    assert!(host.bar_anchors.is_empty());
    assert!(host.held_repeat.is_none());
    assert_eq!(
        records.lock().expect("lock").destroyed_panels,
        vec!["bar:DP-1".to_owned()]
    );
}

#[test]
fn host_runtime_tooltip_watchdog_advances_without_busy_spin() {
    let (mut host, _records) = new_test_host(DisplayCutouts::empty());
    let t0 = Instant::now();
    let req = TooltipRequest {
        owner_id: "ws-1".to_owned(),
        text: "Workspace 1".to_owned(),
        anchor_rect: LogicalRect {
            x: 20.0,
            y: 0.0,
            width: 30.0,
            height: 30.0,
        },
        bar_edge: BarEdge::Top,
        is_panel: false,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(1),
    };

    let _ = host.tooltips.hover_enter(req, t0);
    assert!(!host.tooltips.is_visible());

    // Reveal after initial 400ms delay.
    let t_show = t0 + TOOLTIP_INITIAL_DELAY;
    host.tick_timers(t_show);
    assert!(host.tooltips.is_visible());
    assert_eq!(host.next_timeout(t_show), Some(TOOLTIP_WATCHDOG_INTERVAL));

    // Watchdog fires at +100ms -> transitions to Cooldown (400ms) instead of spinning at 0ms!
    let t_watchdog = t_show + TOOLTIP_WATCHDOG_INTERVAL;
    host.tick_timers(t_watchdog);
    assert!(!host.tooltips.is_visible());
    assert_eq!(host.next_timeout(t_watchdog), Some(TOOLTIP_WARM_WINDOW));

    // Cooldown expires at +400ms -> Idle (`next_timeout == None`, 0% CPU).
    let t_idle = t_watchdog + TOOLTIP_WARM_WINDOW;
    host.tick_timers(t_idle);
    assert_eq!(host.next_timeout(t_idle), None);
}

fn check_command_replies(host: &mut TestHost, records: &Records) {
    // 2. shell_command -> shell_reply for list, panel command, and unknown panel.
    host.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 10,
        target: "shell".to_owned(),
        action: "list".to_owned(),
        args_json: String::new(),
    });
    host.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 11,
        target: "launcher".to_owned(),
        action: "show".to_owned(),
        args_json: r#"["apps"]"#.to_owned(),
    });
    host.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 12,
        target: "missing-panel".to_owned(),
        action: "ping".to_owned(),
        args_json: String::new(),
    });
    host.process_wayland_events();

    let replies = records.lock().expect("lock").shell_replies.clone();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0].0, 10);
    assert!(replies[0].1);
    assert!(replies[0].2.contains("\"launcher\""));
    assert_eq!(replies[1].0, 11);
    assert!(replies[1].1);
    assert_eq!(replies[2].0, 12);
    assert!(!replies[2].1);
}

fn record_bar_anchor(host: &TestHost) {
    // Record an anchor on DP-1 and start a held key repeat on its bar surface.
    host.bar_anchors.record(BarWidgetAnchor {
        owner_id: "clock".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(7),
        section: BarSection::Center,
        order: 0,
        rect: LogicalRect {
            x: 900.0,
            y: 0.0,
            width: 80.0,
            height: 30.0,
        },
        has_panel: false,
    });
}
