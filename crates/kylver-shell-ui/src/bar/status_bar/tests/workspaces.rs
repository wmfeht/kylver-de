// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn workspace_slots_include_minimum_five_plus_higher_occupied_workspace() {
    let snap = demo_snapshot(1, false, BarBackgroundMode::Opaque);
    let slots = build_workspace_slots(&snap.compositor, None, DEFAULT_MIN_WORKSPACES);
    let ids: Vec<u32> = slots.iter().map(|s| s.id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 5, 7]);
    assert_active_workspace(&slots[0]);
    assert_other_workspaces(&slots);
}

fn assert_active_workspace(item: &WorkspacePillItem) {
    assert!(item.active);
    assert_eq!(item.layout_id, "dwindle");
    assert_eq!(item.window_count, 2);
}

fn assert_other_workspaces(slots: &[WorkspacePillItem]) {
    assert!(!slots[2].active);
    assert_eq!(slots[2].window_count, 1);
    let higher = &slots[5];
    assert_eq!(higher.id, 7);
    assert_eq!(higher.window_count, 1);
}

#[test]
fn clicking_workspace_pills_and_brand_button_dispatches_expected_actions() {
    let mut bar = make_test_bar(1, true, BarBackgroundMode::Opaque);
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    // Two initial steps lay out elements and deliver `on_layout` rects into StatusBarState.
    settle_layout(&mut bar, &dispatcher);

    // 1. Clicking inactive workspace pill 3 queues ShellAction::SwitchWorkspaceOnOutput.
    click_rect_center(&mut bar, "bar-ws-3", &dispatcher);
    assert_eq!(
        next_non_tooltip_action(&rx),
        ShellAction::SwitchWorkspaceOnOutput {
            output_name: "DP-1".to_owned(),
            workspace_id: 3,
        }
    );

    // 2. Clicking already-active workspace pill 1 queues ShellAction::CycleLayoutOnOutput.
    click_rect_center(&mut bar, "bar-ws-1", &dispatcher);
    assert_eq!(
        next_non_tooltip_action(&rx),
        ShellAction::CycleLayoutOnOutput("DP-1".to_owned())
    );

    // 3. Clicking Kylver brand/launcher badge queues ShellAction::ToggleLauncher(None).
    click_rect_center(&mut bar, "bar-launcher-btn", &dispatcher);
    assert_eq!(
        next_non_tooltip_action(&rx),
        ShellAction::ToggleLauncher(None)
    );

    // 4. A focused floating window adds no right-hand badges.
    let state = &bar.cpu_runtime().runtime().state;
    for key in [
        "bar-layout-chip",
        "bar-window-count",
        "bar-floating-indicator",
    ] {
        assert!(
            state.layout_rect(key).is_none(),
            "{key} must not be rendered"
        );
    }
}

#[test]
fn workspace_slots_omit_empty_inactive_higher_workspaces_but_keep_occupied_active_or_urgent() {
    let proto = CompositorSnapshot {
        outputs: vec![OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 9,
            active_layout: "master".to_owned(),
            workspaces: vec![
                WorkspaceSnapshot {
                    id: 1,
                    name: "1".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 6,
                    name: "6".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 7,
                    name: "7".to_owned(),
                    layout_id: "dwindle".to_owned(),
                    window_count: 2,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 8,
                    name: "8".to_owned(),
                    layout_id: "scroll".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: true,
                },
                WorkspaceSnapshot {
                    id: 9,
                    name: "9".to_owned(),
                    layout_id: "floating".to_owned(),
                    window_count: 0,
                    active: true,
                    urgent: false,
                },
            ],
            ..OutputSummary::default()
        }],
        ..CompositorSnapshot::default()
    };
    let compositor = KylverCompositorSnapshot::from_protocol(proto);
    let slots = build_workspace_slots(&compositor, None, DEFAULT_MIN_WORKSPACES);
    let ids: Vec<u32> = slots.iter().map(|s| s.id).collect();
    // 1..=5 always shown; 6 is empty+inactive+non-urgent and MUST be omitted;
    // 7 (occupied), 8 (urgent), and 9 (active) MUST remain.
    assert_eq!(ids, vec![1, 2, 3, 4, 5, 7, 8, 9]);
    assert!(!ids.contains(&6));
}

#[test]
fn stashed_window_does_not_create_phantom_workspace_pill_or_inflate_window_count() {
    let snap = KylverCompositorSnapshot::from_protocol(CompositorSnapshot {
        wayland_display: "wayland-bar-stash-test".to_owned(),
        focused_window_id: Some(10),
        outputs: vec![OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 1,
            active_layout: "kylver.master".to_owned(),
            workspaces: vec![WorkspaceSnapshot {
                id: 1,
                name: "1".to_owned(),
                layout_id: "kylver.master".to_owned(),
                window_count: 1,
                active: true,
                urgent: false,
            }],
            ..OutputSummary::default()
        }],
        windows: vec![
            WindowSummary {
                id: 10,
                app_id: "foot".to_owned(),
                title: "Active".to_owned(),
                workspace_id: 1,
                focused: true,
                geometry: [0, 32, 1280, 868],
                ..WindowSummary::default()
            },
            WindowSummary {
                id: 20,
                app_id: "firefox".to_owned(),
                title: "Stashed WS 2".to_owned(),
                workspace_id: 2,
                stashed: true,
                suspend_state: "process_frozen".to_owned(),
                geometry: [0, 32, 1280, 868],
                ..WindowSummary::default()
            },
            WindowSummary {
                id: 21,
                app_id: "code".to_owned(),
                title: "Stashed WS 1".to_owned(),
                workspace_id: 1,
                stashed: true,
                suspend_state: "wayland_suspended".to_owned(),
                geometry: [0, 32, 1280, 868],
                ..WindowSummary::default()
            },
        ],
        ..CompositorSnapshot::default()
    });

    let pills = build_workspace_slots(&snap, None, 1);
    assert!(
        pills.iter().all(|p| p.id != 2),
        "stashed window on WS 2 must not create a phantom occupied WS 2 pill: {pills:?}"
    );
    let ws1 = pills.iter().find(|p| p.id == 1).expect("WS 1 pill");
    assert_eq!(
        ws1.window_count, 1,
        "stashed window on WS 1 must not inflate WS 1 window_count"
    );
}

#[test]
fn status_bar_live_updates_workspace_strip_on_config_workspace_count_change() {
    let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);

    let _ = bar
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("initial step");
    assert_eq!(
        bar.cpu_runtime().runtime().state.effective_min_workspaces(),
        5
    );
    assert!(bar.cpu_runtime().runtime().find("bar-ws-5").is_some());
    assert!(bar.cpu_runtime().runtime().find("bar-ws-8").is_none());

    // Raise ShellConfig.workspace_count to 8 -> bar-ws-8 appears live.
    bar.on_context(&expanded_context(&output));
    let _ = bar
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step after workspace_count = 8");
    assert_eq!(
        bar.cpu_runtime().runtime().state.effective_min_workspaces(),
        8
    );
    for id in 1..=8 {
        assert!(
            bar.cpu_runtime()
                .runtime()
                .find(&format!("bar-ws-{id}"))
                .is_some(),
            "expected bar-ws-{id} when workspace_count = 8"
        );
    }

    // Lower ShellConfig.workspace_count to 3 with an occupied window on workspace 7 ->
    // shows 1..=3 plus occupied workspace 7 (never hides occupied workspaces).
    bar.on_context(&reduced_context(output));
    let _ = bar
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step after workspace_count = 3");
    assert_eq!(
        bar.cpu_runtime().runtime().state.effective_min_workspaces(),
        3
    );
    assert_reduced_strip(&bar);
}

fn assert_reduced_strip(bar: &TestBar) {
    assert!(bar.cpu_runtime().runtime().find("bar-ws-3").is_some());
    assert!(bar.cpu_runtime().runtime().find("bar-ws-4").is_none());
    assert!(bar.cpu_runtime().runtime().find("bar-ws-7").is_some());
}

fn expanded_context(output: &OutputInfo) -> SurfaceContext {
    let mut snap8 = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
    snap8.config.workspace_count = 8;
    SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(snap8),
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    )
}

fn reduced_context(output: OutputInfo) -> SurfaceContext {
    let mut snap3 = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
    snap3.config.workspace_count = 3;
    let mut raw_comp = snap3.compositor.raw().clone();
    raw_comp.outputs[0].workspaces.push(WorkspaceSnapshot {
        id: 7,
        name: "7".to_owned(),
        layout_id: "master".to_owned(),
        window_count: 1,
        active: false,
        urgent: false,
    });
    snap3.compositor = KylverCompositorSnapshot::from_protocol(raw_comp);
    SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(snap3),
        Some(output),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    )
}

fn visible_workspace(id: u32, active: bool, window_count: usize) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        id,
        name: id.to_string(),
        layout_id: "master".to_owned(),
        window_count,
        active,
        urgent: false,
    }
}

fn output_showing(
    name: &str,
    active_workspace: u32,
    focused: bool,
    workspaces: Vec<WorkspaceSnapshot>,
) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        active_workspace,
        active_layout: "master".to_owned(),
        workspaces,
        focused,
        ..OutputSummary::default()
    }
}

fn two_output_compositor() -> KylverCompositorSnapshot {
    KylverCompositorSnapshot::from_protocol(CompositorSnapshot {
        outputs: vec![
            output_showing(
                "eDP-1",
                2,
                true,
                vec![
                    visible_workspace(2, true, 2),
                    visible_workspace(7, false, 1),
                ],
            ),
            output_showing("HDMI-A-1", 1, false, vec![visible_workspace(1, true, 0)]),
        ],
        ..CompositorSnapshot::default()
    })
}

fn active_ids(slots: &[WorkspacePillItem]) -> Vec<u32> {
    slots.iter().filter(|s| s.active).map(|s| s.id).collect()
}

#[test]
fn workspace_slots_render_each_outputs_own_slice() {
    let compositor = two_output_compositor();
    let edp = build_workspace_slots(&compositor, Some("eDP-1"), DEFAULT_MIN_WORKSPACES);
    let hdmi = build_workspace_slots(&compositor, Some("HDMI-A-1"), DEFAULT_MIN_WORKSPACES);
    assert_eq!(active_ids(&edp), vec![2]);
    assert_eq!(active_ids(&hdmi), vec![1]);
    let ids = |slots: &[WorkspacePillItem]| slots.iter().map(|s| s.id).collect::<Vec<_>>();
    assert_eq!(ids(&edp), vec![1, 2, 3, 4, 5, 7]);
    assert_eq!(ids(&hdmi), vec![1, 2, 3, 4, 5]);
}

#[test]
fn workspace_slots_fall_back_to_focused_workspace_without_a_known_output() {
    let compositor = two_output_compositor();
    let unknown = build_workspace_slots(&compositor, Some("DP-9"), DEFAULT_MIN_WORKSPACES);
    let none = build_workspace_slots(&compositor, None, DEFAULT_MIN_WORKSPACES);
    assert_eq!(active_ids(&unknown), vec![2]);
    assert_eq!(active_ids(&none), vec![2]);
}

#[test]
fn workspace_slots_isolate_high_workspace_to_owning_output() {
    let compositor = KylverCompositorSnapshot::from_protocol(CompositorSnapshot {
        outputs: vec![
            output_showing("eDP-1", 1, true, vec![visible_workspace(1, true, 0)]),
            output_showing("HDMI-A-1", 9, false, vec![visible_workspace(9, true, 0)]),
        ],
        ..CompositorSnapshot::default()
    });
    let edp = build_workspace_slots(&compositor, Some("eDP-1"), DEFAULT_MIN_WORKSPACES);
    let hdmi = build_workspace_slots(&compositor, Some("HDMI-A-1"), DEFAULT_MIN_WORKSPACES);
    assert!(
        edp.iter().all(|s| s.id != 9),
        "WS 9 belongs to HDMI-A-1, not eDP-1"
    );
    assert!(
        hdmi.iter().any(|s| s.id == 9 && s.active),
        "HDMI-A-1 must display its active overflow WS 9"
    );
}
