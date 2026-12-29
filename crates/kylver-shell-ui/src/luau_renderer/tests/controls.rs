// SPDX-License-Identifier: MIT

use super::*;

mod accessibility;
mod action_layout;

fn mute_button(width: f32, height: f32) -> ViewNode {
    ViewNode::Button {
        props: NodeProps {
            style: NodeStyle {
                width: Some(width),
                height: Some(height),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("mute-btn".to_owned()),
                on_press: Some(ActionRef::with_payload("toggle_mute", json!({ "sink": 1 }))),
                ..ActionBinding::default()
            },
        },
        label: "Mute".to_owned(),
        icon: Some("volume-x".to_owned()),
        icon_color: None,
        variant: ButtonVariant::Primary,
        disabled: false,
        active: false,
    }
}

#[test]
fn disabled_panel_buttons_do_not_advertise_click_actions() {
    use rune::rune_a11y::{Action, Role};

    for disabled in [true, false] {
        let mut button = mute_button(120.0, 32.0);
        if let ViewNode::Button { disabled: flag, .. } = &mut button {
            *flag = disabled;
        }
        let state = TestRuntimeState {
            tree: Some(button),
            ..Default::default()
        };
        let mut rt = rune::Runtime::new(
            state,
            render_audio,
            (180.0, 60.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.016);
        let tree = rt.accessibility_tree();
        let (_, button) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Button && node.label() == Some("Mute"))
            .expect("mute button");
        assert_eq!(button.is_disabled(), disabled);
        assert_eq!(button.supports_action(Action::Click), !disabled);
    }
}

fn action_row() -> ViewNode {
    ViewNode::Row {
        props: NodeProps {
            style: NodeStyle {
                gap: Some(6.0),
                ..NodeStyle::default()
            },
            events: ActionBinding::default(),
        },
        children: vec![
            mute_button(120.0, 32.0),
            ViewNode::Icon {
                props: NodeProps::default(),
                source: IconSource::Named("wifi".to_owned()),
                size: Some(16.0),
                font_family: None,
                color: Some("accent".to_owned()),
            },
            ViewNode::Dot {
                props: NodeProps::default(),
                diameter: 8.0,
                fill: Some("success".to_owned()),
                border_color: None,
                border_width: None,
            },
        ],
    }
}

fn collapsing_button(height: f32) -> ViewNode {
    let mut button = mute_button(140.0, height);
    let ViewNode::Button { props, .. } = &mut button else {
        unreachable!();
    };
    props.style.motion = Some(kylver_luau::SpringSpec::Preset("snap".into()));
    props.events.on_collapsed = Some(Box::new(ActionRef::with_payload(
        "closed",
        json!({"sink":1}),
    )));
    ViewNode::Row {
        props: NodeProps::default(),
        children: vec![button],
    }
}

#[test]
fn button_reports_collapse_once_after_its_drawn_height_reaches_zero() {
    let sink = Arc::new(RecordingSink::default());
    let state = TestRuntimeState {
        tree: Some(collapsing_button(36.0)),
        sink: Arc::clone(&sink),
        ..Default::default()
    };
    let mut rt = CpuPanelRuntime::new("collapse", state, render_audio, (200.0, 60.0), 1.0)
        .expect("button runtime");
    rt.step_frame(0.0, Default::default()).expect("layout");
    rt.update_state(|s, _| {
        s.tree = Some(collapsing_button(0.0));
        true
    });
    let height = |rt: &CpuPanelRuntime<TestRuntimeState>| {
        rt.runtime()
            .presented("luau:audio:mute-btn")
            .expect("button")
            .0[3]
    };
    for _ in 0..120 {
        if !rt.needs_frame() {
            break;
        }
        rt.step_frame(1.0 / 60.0, Default::default())
            .expect("frame");
        if height(&rt) > 0.0 {
            assert!(sink.events.lock().expect("events").is_empty());
        }
    }
    assert_eq!(height(&rt), 0.0);
    assert_eq!(
        *sink.events.lock().expect("events"),
        [("audio".into(), "closed".into(), json!({"sink":1}))]
    );
}

fn profile_selector() -> ViewNode {
    ViewNode::Segmented {
        props: NodeProps::default(),
        selected: Some("balanced".to_owned()),
        options: vec![
            ChoiceOption {
                value: "saver".to_owned(),
                label: "Saver".to_owned(),
                icon: None,
                disabled: false,
            },
            ChoiceOption {
                value: "balanced".to_owned(),
                label: "Balanced".to_owned(),
                icon: None,
                disabled: false,
            },
        ],
        disabled: false,
        on_change: Some(ActionRef::new("set_profile")),
    }
}

#[test]
fn switch_and_radio_accessibility_matches_checked_and_disabled_state() {
    use rune::rune_a11y::{Action, Role, Toggled};

    let mut picker = profile_selector();
    let ViewNode::Segmented { options, .. } = &mut picker else {
        unreachable!()
    };
    options[0].disabled = true;
    let switch = |name: &str, checked, disabled| ViewNode::Toggle {
        props: NodeProps::default(),
        label: name.into(),
        description: None,
        checked,
        disabled,
        on_change: Some(ActionRef::new("toggle")),
    };
    let state = TestRuntimeState {
        tree: Some(ViewNode::Col {
            props: NodeProps::default(),
            children: vec![
                picker,
                switch("Limit", true, true),
                switch("Top up", false, false),
            ],
        }),
        ..Default::default()
    };
    let mut rt = rune::Runtime::new(
        state,
        render_audio,
        (360.0, 180.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.016);
    let tree = rt.accessibility_tree();
    for (label, role, checked, disabled) in [
        ("Saver", Role::RadioButton, Toggled::False, true),
        ("Balanced", Role::RadioButton, Toggled::True, false),
        ("Limit", Role::Switch, Toggled::True, true),
        ("Top up", Role::Switch, Toggled::False, false),
    ] {
        let (_, node) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .unwrap_or_else(|| panic!("missing {label}"));
        assert_eq!(node.toggled(), Some(checked), "{label}");
        assert_eq!(node.is_disabled(), disabled, "{label}");
        assert_eq!(node.supports_action(Action::Click), !disabled, "{label}");
    }
}

fn audio_menu() -> ViewNode {
    ViewNode::Scroll {
        props: NodeProps {
            style: NodeStyle {
                height: Some(60.0),
                ..NodeStyle::default()
            },
            events: ActionBinding::default(),
        },
        axis: ScrollAxis::Vertical,
        children: vec![ViewNode::MenuRow {
            props: NodeProps::default(),
            label: "Built-in Audio".to_owned(),
            subtitle: Some("Analog Stereo".to_owned()),
            icon: Some("audio".to_owned()),
            trailing_text: Some("Default".to_owned()),
            checked: true,
            checkable: true,
            has_submenu: false,
            disabled: false,
            danger: false,
        }],
    }
}

fn volume_canvas() -> ViewNode {
    ViewNode::Canvas {
        props: NodeProps::default(),
        width: 120.0,
        height: 36.0,
        ops: vec![
            CanvasOp::Rect {
                x: 0.0,
                y: 0.0,
                width: 120.0,
                height: 36.0,
                fill: Some("bg.raised".to_owned()),
                stroke: Some("border".to_owned()),
                stroke_width: Some(1.0),
                radius: Some(4.0),
            },
            CanvasOp::Polyline {
                points: vec![
                    CanvasPoint { x: 4.0, y: 28.0 },
                    CanvasPoint { x: 40.0, y: 12.0 },
                    CanvasPoint { x: 112.0, y: 20.0 },
                ],
                stroke: "accent".to_owned(),
                stroke_width: Some(2.0),
                closed: false,
            },
            CanvasOp::Text {
                x: 8.0,
                y: 8.0,
                text: "65%".to_owned(),
                color: Some("text.strong".to_owned()),
                font_size: Some(11.0),
                font_family: Some("mono".to_owned()),
                align: TextAlign::Left,
            },
        ],
    }
}

fn audio_progress() -> ViewNode {
    ViewNode::Progress {
        props: NodeProps::default(),
        fraction: 0.65,
        tick: Some(0.8),
        pulsing: false,
        striped: false,
        height: Some(6.0),
        color: Some("accent".to_owned()),
        track_color: None,
    }
}

fn audio_panel() -> ViewNode {
    ViewNode::Col {
        props: NodeProps {
            style: NodeStyle {
                width: Some(360.0),
                padding: Some(EdgeInsets::all(10.0)),
                gap: Some(6.0),
                bg: Some("popup.bg".to_owned()),
                ..NodeStyle::default()
            },
            events: ActionBinding::default(),
        },
        children: vec![
            ViewNode::PanelHero {
                props: NodeProps::default(),
                icon: Some("volume-2".to_owned()),
                icon_font_family: None,
                icon_size: None,
                title: "Audio Control".to_owned(),
                subtitle: Some("PipeWire".to_owned()),
                trailing: None,
            },
            ViewNode::SectionHeader {
                props: NodeProps::default(),
                title: "Controls".to_owned(),
                trailing: None,
            },
            action_row(),
            ViewNode::Toggle {
                props: NodeProps::default(),
                label: "Do Not Disturb".to_owned(),
                description: Some("Silence alerts".to_owned()),
                checked: false,
                disabled: false,
                on_change: Some(ActionRef::new("set_dnd")),
            },
            ViewNode::Slider {
                props: NodeProps::default(),
                label: Some("Volume".to_owned()),
                min: 0.0,
                max: 100.0,
                step: Some(5.0),
                value: 65.0,
                unit: Some("%".to_owned()),
                ticks: Vec::new(),
                muted: false,
                disabled: false,
                on_change: Some(ActionRef::new("set_volume")),
                on_commit: None,
            },
            audio_progress(),
            profile_selector(),
            ViewNode::Separator {
                props: NodeProps::default(),
                vertical: false,
            },
            audio_menu(),
            volume_canvas(),
        ],
    }
}

#[test]
fn renders_all_major_view_nodes_and_fires_action_callbacks_in_cpu_runtime() {
    let sink = Arc::new(RecordingSink::default());

    let tree = audio_panel();

    let state = TestRuntimeState {
        tree: Some(tree),
        sink: Arc::clone(&sink),
        actions: Vec::new(),
    };

    let mut rt = CpuPanelRuntime::new("test-luau-view", state, render_audio, (380.0, 520.0), 1.0)
        .expect("create cpu panel runtime");
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
    let _ = rt
        .step_frame(0.0, Default::default())
        .expect("initial frame");
    assert!(
        !rt.instances().is_empty(),
        "rendered ViewNode tree must emit Rune instances"
    );

    // Standalone button click test at deterministic top-left coordinates.
    let click_sink = Arc::new(RecordingSink::default());
    let click_state = TestRuntimeState {
        tree: Some(mute_button(140.0, 36.0)),
        sink: Arc::clone(&click_sink),
        actions: Vec::new(),
    };
    let mut click_rt = CpuPanelRuntime::new(
        "test-luau-click",
        click_state,
        render_audio,
        (200.0, 60.0),
        1.0,
    )
    .expect("create click runtime");
    let _ = click_rt
        .step_frame(0.0, Default::default())
        .expect("initial click layout");
    click_rt.pointer_move(40.0, 18.0);
    click_rt.pointer_button(40.0, 18.0, PointerButton::Primary, true);
    click_rt.pointer_button(40.0, 18.0, PointerButton::Primary, false);
    let _ = click_rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("frame after click");

    let recorded = click_sink.events.lock().expect("recorded lock");
    assert_eq!(recorded.len(), 1);

    let event = &recorded[0];
    assert_eq!(event.0, "audio");
    assert_eq!(event.1, "toggle_mute");
    assert_eq!(event.2, json!({"sink":1}));
}

#[test]
fn wheel_event_emits_single_detent_steps_and_slider_commits_on_release() {
    check_wheel_steps();
    check_slider_drag();
}

fn check_wheel_steps() {
    // 1. Single Wayland mouse wheel click (`dy = +15.0` up, `dy = -15.0` down) must emit 1 step.
    let wheel_sink = Arc::new(RecordingSink::default());
    let wheel_state = TestRuntimeState {
        tree: Some(ViewNode::Box {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(120.0),
                    height: Some(40.0),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some("wheel-target".to_owned()),
                    on_wheel: Some(ActionRef::new("wheel_volume")),
                    ..ActionBinding::default()
                },
            },
            children: Vec::new(),
        }),
        sink: Arc::clone(&wheel_sink),
        actions: Vec::new(),
    };
    let mut wheel_rt =
        CpuPanelRuntime::new("test-wheel", wheel_state, render_audio, (160.0, 60.0), 1.0)
            .expect("wheel runtime");
    let _ = wheel_rt
        .step_frame(0.0, Default::default())
        .expect("layout");
    wheel_rt.pointer_move(40.0, 20.0);
    wheel_rt.pointer_scroll(40.0, 20.0, 0.0, 15.0);
    let _ = wheel_rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("after up wheel");
    wheel_rt.pointer_scroll(40.0, 20.0, 0.0, -15.0);
    let _ = wheel_rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("after down wheel");

    let events = wheel_sink.events.lock().expect("wheel events");
    assert_eq!(events.len(), 2, "expected 2 wheel actions, got {events:?}");

    for (event, step, direction) in [(&events[0], 1, "up"), (&events[1], -1, "down")] {
        assert_eq!(event.2["steps_y"], json!(step));
        assert_eq!(event.2["step_y"], json!(step));
        assert_eq!(event.2["direction"], json!(direction));
    }
}

#[derive(Default)]
struct WheelTestState {
    tree: Option<ViewNode>,
    sink: Arc<RecordingSink>,
    wheel_state: WheelState,
}

impl LuauHostTarget for WheelTestState {
    fn emit_shell_action(&mut self, _action: ShellAction) {}
}

fn render_wheel_test(s: &WheelTestState, _cx: &mut rune::Cx<WheelTestState>) -> El {
    let look = KylverLook::default();
    let mut ctx = RenderViewCtx::panel(
        &look,
        "audio",
        Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
    );
    ctx.wheel_state = Some(&s.wheel_state);
    let el = s.tree.as_ref().map_or_else(el, |node| {
        render_view_node_for::<WheelTestState>(node, &ctx)
    });
    s.wheel_state.finish_frame();
    el
}

#[test]
fn wheel_event_v120_emits_single_step_and_accumulates_hires_quarters() {
    let sink = Arc::new(RecordingSink::default());
    let state = WheelTestState {
        tree: Some(ViewNode::Box {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(120.0),
                    height: Some(40.0),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some("wheel-v120-target".to_owned()),
                    on_wheel: Some(ActionRef::new("wheel_volume")),
                    ..ActionBinding::default()
                },
            },
            children: Vec::new(),
        }),
        sink: Arc::clone(&sink),
        wheel_state: WheelState::default(),
    };
    let mut rt = CpuPanelRuntime::new(
        "test-wheel-v120",
        state,
        render_wheel_test,
        (160.0, 60.0),
        1.0,
    )
    .expect("wheel runtime");
    let _ = rt.step_frame(0.0, Default::default()).expect("layout");
    rt.pointer_move(40.0, 20.0);

    rt.pointer_wheel(
        rune::WheelEvent::new(0.0, -120.0)
            .at(40.0, 20.0)
            .notch(true)
            .ticks(Some(-1.0)),
    );
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("after v120 detent");

    for _ in 0..4 {
        rt.pointer_wheel(
            rune::WheelEvent::new(0.0, 30.0)
                .at(40.0, 20.0)
                .ticks(Some(0.25)),
        );
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("after quarter detent");
    }

    let events = sink.events.lock().expect("v120 events");
    assert_eq!(
        events.len(),
        2,
        "expected 1 full detent + 1 accumulated quarter-detent step, got {events:?}"
    );
    assert_eq!(events[0].2["steps_y"], json!(-1));
    assert_eq!(events[1].2["steps_y"], json!(1));
}

fn layout_slider(state: TestRuntimeState, height: f32) -> CpuPanelRuntime<TestRuntimeState> {
    let mut rt = CpuPanelRuntime::new("test-slider", state, render_audio, (220.0, height), 1.0)
        .expect("slider runtime");
    rt.step_frame(0.0, Default::default()).expect("layout");
    rt
}

#[test]
fn slider_places_mixed_ticks_in_the_numeric_range_and_keeps_labels_in_bounds() {
    let tick = |value, label: Option<&str>| kylver_luau::SliderTick {
        value,
        label: label.map(str::to_owned),
        snap: false,
        snap_threshold: None,
    };
    let state = TestRuntimeState {
        tree: Some(ViewNode::Slider {
            props: NodeProps::default(),
            label: Some("Warmth".into()),
            min: 2500.0,
            max: 6500.0,
            step: Some(100.0),
            value: 4000.0,
            unit: Some("K".into()),
            ticks: vec![
                tick(6500.0, Some("Day")),
                tick(3000.0, None),
                tick(4000.0, Some("Warm")),
            ],
            muted: false,
            disabled: false,
            on_change: None,
            on_commit: None,
        }),
        ..Default::default()
    };
    let rt = layout_slider(state, 80.0);
    let elements = rt.runtime().elements();
    let mut centers: Vec<_> = elements
        .iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.contains("-tick-")))
        .filter(|e| e.text.is_none())
        .map(|e| e.rect[0] + e.rect[2] / 2.0)
        .collect();
    centers.sort_by(f32::total_cmp);
    assert_eq!(centers.len(), 3);
    for (x, expected) in centers.iter().zip([27.5, 82.5, 220.0]) {
        assert!(
            (x - expected).abs() <= 1.0,
            "tick at {x}, expected {expected}"
        );
    }
    for text in ["Warmth", "4000K", "Day", "Warm"] {
        let el = elements
            .iter()
            .find(|e| e.text.as_deref() == Some(text))
            .expect("label");
        assert!(el.rect[0] >= 0.0 && el.rect[0] + el.rect[2] <= 220.0);
    }
}

fn volume_slider() -> TestRuntimeState {
    TestRuntimeState {
        tree: Some(ViewNode::Slider {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(200.0),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some("vol-slider".to_owned()),
                    tooltip: Some("Output volume".to_owned()),
                    ..ActionBinding::default()
                },
            },
            label: None,
            min: 0.0,
            max: 100.0,
            step: Some(1.0),
            value: 50.0,
            unit: None,
            ticks: Vec::new(),
            muted: false,
            disabled: false,
            on_change: Some(ActionRef::new("change")),
            on_commit: Some(ActionRef::new("commit")),
        }),
        ..Default::default()
    }
}

fn check_slider_drag() {
    let slider_state = volume_slider();
    let slider_sink = Arc::clone(&slider_state.sink);
    let mut slider_rt = layout_slider(slider_state, 60.0);

    let items: Vec<Value> =
        serde_json::from_str(&slider_rt.runtime().a11y_json()).expect("accessibility tree");
    let track = items.iter().find(|v| v["o"] == "slider").expect("slider");
    assert_eq!(track["t"], "Output volume");
    assert_eq!(track["rg"], json!([0.0, 100.0, 50.0]));
    assert_eq!(track["vt"], "50");

    // A tooltip names the slider without reserving a header or gap above the track.
    slider_rt.pointer_move(40.0, 10.0);
    slider_rt.pointer_button(40.0, 10.0, PointerButton::Primary, true);
    let _ = slider_rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("slider down");
    slider_rt.pointer_move(160.0, 10.0);
    let _ = slider_rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("slider move");
    slider_rt.pointer_button(160.0, 10.0, PointerButton::Primary, false);
    let _ = slider_rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("slider up");

    check_slider_events(&slider_sink);
}

fn check_slider_events(slider_sink: &RecordingSink) {
    let s_events = slider_sink.events.lock().expect("slider events");
    let changes: Vec<f64> = s_events
        .iter()
        .filter(|(_, act, _)| act == "change")
        .filter_map(|(_, _, p)| p["value"].as_f64())
        .collect();

    assert!(
        changes.len() >= 2,
        "expected multiple on_change events, got {s_events:?}"
    );
    assert!(
        changes.first().expect("first") < changes.last().expect("last"),
        "dragging slider left->right must increase value, got {changes:?}"
    );

    let commits: Vec<f64> = s_events
        .iter()
        .filter(|(_, act, _)| act == "commit")
        .filter_map(|(_, _, p)| p["value"].as_f64())
        .collect();

    assert_eq!(
        commits.len(),
        1,
        "expected exactly one on_commit on release, got {s_events:?}"
    );
    assert!(
        (commits[0] - 80.0).abs() <= 2.0,
        "expected commit value near 80, got {}",
        commits[0]
    );
}

fn boosted_volume_slider(value: f64, tick: kylver_luau::SliderTick) -> TestRuntimeState {
    TestRuntimeState {
        tree: Some(ViewNode::Slider {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(150.0),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some("boost-slider".to_owned()),
                    tooltip: Some("Boosted volume".to_owned()),
                    ..ActionBinding::default()
                },
            },
            label: None,
            min: 0.0,
            max: 150.0,
            step: Some(1.0),
            value,
            unit: None,
            ticks: vec![tick],
            muted: false,
            disabled: false,
            on_change: Some(ActionRef::new("change")),
            on_commit: Some(ActionRef::new("commit")),
        }),
        ..Default::default()
    }
}

fn drag_to_x(rt: &mut CpuPanelRuntime<TestRuntimeState>, sink: &RecordingSink, x: f32) -> f64 {
    rt.pointer_move(20.0, 10.0);
    rt.pointer_button(20.0, 10.0, PointerButton::Primary, true);
    let _ = rt.step_frame(1.0 / 60.0, Default::default());
    rt.pointer_move(x, 10.0);
    let _ = rt.step_frame(1.0 / 60.0, Default::default());
    rt.pointer_button(x, 10.0, PointerButton::Primary, false);
    let _ = rt.step_frame(1.0 / 60.0, Default::default());
    let events = sink.events.lock().expect("events");
    events
        .iter()
        .rev()
        .find(|(_, act, _)| act == "commit")
        .and_then(|(_, _, p)| p["value"].as_f64())
        .expect("commit value")
}

#[test]
fn slider_snap_tick_snaps_lightly_on_drag_and_leaves_keyboard_untrapped() {
    let snap_tick = kylver_luau::SliderTick {
        value: 100.0,
        label: None,
        snap: true,
        snap_threshold: None,
    };
    let state = boosted_volume_slider(100.0, snap_tick.clone());
    let sink = Arc::clone(&state.sink);
    let mut rt = layout_slider(state, 60.0);
    assert_eq!(drag_to_x(&mut rt, &sink, 98.0), 100.0);
    assert_eq!(drag_to_x(&mut rt, &sink, 102.0), 100.0);
    assert_eq!(drag_to_x(&mut rt, &sink, 95.0), 95.0);
    assert_eq!(drag_to_x(&mut rt, &sink, 105.0), 105.0);

    // Explicit snap_threshold overrides default (3.75 for 0..150).
    let custom_tick = kylver_luau::SliderTick {
        value: 100.0,
        label: None,
        snap: true,
        snap_threshold: Some(8.0),
    };
    let custom_state = boosted_volume_slider(50.0, custom_tick);
    let custom_sink = Arc::clone(&custom_state.sink);
    let mut custom_rt = layout_slider(custom_state, 60.0);
    assert_eq!(drag_to_x(&mut custom_rt, &custom_sink, 93.0), 100.0);
    assert_eq!(drag_to_x(&mut custom_rt, &custom_sink, 90.0), 90.0);

    // Backward-compatible snap = false does not snap.
    let plain_tick = kylver_luau::SliderTick {
        value: 100.0,
        label: None,
        snap: false,
        snap_threshold: None,
    };
    let plain_state = boosted_volume_slider(50.0, plain_tick);
    let plain_sink = Arc::clone(&plain_state.sink);
    let mut plain_rt = layout_slider(plain_state, 60.0);
    assert_eq!(drag_to_x(&mut plain_rt, &plain_sink, 98.0), 98.0);

    // Keyboard stepping from 100 moves precisely to 101 and 99 without trapping.
    let kb_state = boosted_volume_slider(100.0, snap_tick);
    let kb_sink = Arc::clone(&kb_state.sink);
    let mut kb_rt = layout_slider(kb_state, 60.0);
    kb_rt.set_keyboard_focus(true);
    for key in [rune::Key::Tab, rune::Key::Right, rune::Key::Left] {
        kb_rt.key_event(key.clone().into(), true, false);
        kb_rt.key_event(key.into(), false, false);
        let _ = kb_rt.step_frame(1.0 / 60.0, Default::default());
    }
    let commits: Vec<f64> = kb_sink
        .events
        .lock()
        .expect("events")
        .iter()
        .filter(|(_, act, _)| act == "commit")
        .filter_map(|(_, _, p)| p["value"].as_f64())
        .collect();
    assert_eq!(commits, [101.0, 99.0]);
}

#[test]
fn continuous_slider_snap_tick_emits_exact_f64_target_and_keeps_keyboard_untrapped() {
    let mut continuous = boosted_volume_slider(
        100.0,
        kylver_luau::SliderTick {
            value: 100.0,
            label: None,
            snap: true,
            snap_threshold: None,
        },
    );
    if let Some(ViewNode::Slider { step, .. }) = &mut continuous.tree {
        *step = None;
    }
    let sink = Arc::clone(&continuous.sink);
    let mut rt = layout_slider(continuous, 60.0);

    assert_eq!(drag_to_x(&mut rt, &sink, 98.0), 100.0);
    assert_eq!(drag_to_x(&mut rt, &sink, 102.0), 100.0);
    let below = drag_to_x(&mut rt, &sink, 95.0);
    assert!((below - 95.0).abs() < 0.01, "expected ~95.0, got {below}");

    // Keyboard stepping with default step (span / 100 = 1.5) moves off 100 cleanly.
    let mut kb_state = boosted_volume_slider(
        100.0,
        kylver_luau::SliderTick {
            value: 100.0,
            label: None,
            snap: true,
            snap_threshold: None,
        },
    );
    if let Some(ViewNode::Slider { step, .. }) = &mut kb_state.tree {
        *step = None;
    }
    let kb_sink = Arc::clone(&kb_state.sink);
    let mut kb_rt = layout_slider(kb_state, 60.0);
    kb_rt.set_keyboard_focus(true);
    for key in [rune::Key::Tab, rune::Key::Right, rune::Key::Left] {
        kb_rt.key_event(key.clone().into(), true, false);
        kb_rt.key_event(key.into(), false, false);
        let _ = kb_rt.step_frame(1.0 / 60.0, Default::default());
    }
    let commits: Vec<f64> = kb_sink
        .events
        .lock()
        .expect("events")
        .iter()
        .filter(|(_, act, _)| act == "commit")
        .filter_map(|(_, _, p)| p["value"].as_f64())
        .collect();
    assert_eq!(commits, [101.5, 98.5]);
}
