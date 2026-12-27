// SPDX-License-Identifier: MIT

use super::*;

use kylver_luau::{
    BoxShadowSpec, LinearGradientSpec, LinearGradientStop, LoopOpacitySpec, LoopRotateSpec,
    SpringSpec, TransitionSpec,
};

fn hostile_style() -> NodeStyle {
    NodeStyle {
        width: Some(f32::NAN),
        height: Some(f32::INFINITY),
        padding: Some(EdgeInsets {
            top: f32::NAN,
            right: f32::INFINITY,
            bottom: f32::NEG_INFINITY,
            left: -10.0,
        }),
        margin: Some(EdgeInsets {
            top: f32::NAN,
            right: f32::INFINITY,
            bottom: f32::NEG_INFINITY,
            left: f32::NAN,
        }),
        gap: Some(f32::NAN),
        border_color: Some("border".to_owned()),
        border_width: Some(f32::NAN),
        translate_x: Some(f32::NAN),
        translate_y: Some(f32::INFINITY),
        origin: Some([f32::NAN, f32::NEG_INFINITY]),
        gradient: Some(hostile_gradient()),
        shadow: Some(vec![BoxShadowSpec {
            x: f32::NAN,
            y: f32::INFINITY,
            blur: f32::NAN,
            spread: f32::NEG_INFINITY,
            color: "black".to_owned(),
            inset: false,
        }]),
        motion: Some(SpringSpec::Custom {
            duration: f32::NAN,
            bounce: f32::INFINITY,
        }),
        transition: Some(TransitionSpec {
            opacity: Some(f32::NAN),
            scale: Some(f32::INFINITY),
            offset_x: Some(f32::NAN),
            offset_y: Some(f32::NEG_INFINITY),
            blur: Some(f32::NAN),
            enter_spring: None,
            exit_spring: None,
            enter_in_instant: false,
        }),
        loop_opacity: Some(LoopOpacitySpec {
            period: f32::NAN,
            low: f32::NAN,
            high: f32::INFINITY,
            fps: None,
        }),
        loop_rotate: Some(LoopRotateSpec {
            period: f32::NAN,
            fps: None,
        }),
        ..NodeStyle::default()
    }
}

fn hostile_gradient() -> LinearGradientSpec {
    LinearGradientSpec {
        angle_deg: f32::NAN,
        stops: vec![
            LinearGradientStop {
                pos: f32::NAN,
                color: "accent".to_owned(),
            },
            LinearGradientStop {
                pos: f32::INFINITY,
                color: "bg.base".to_owned(),
            },
        ],
    }
}

fn hostile_canvas() -> ViewNode {
    ViewNode::Canvas {
        props: NodeProps::default(),
        width: f32::NAN,
        height: f32::INFINITY,
        ops: vec![
            CanvasOp::Rect {
                x: f32::NAN,
                y: 0.0,
                width: 10.0,
                height: 10.0,
                fill: Some("accent".to_owned()),
                stroke: Some("border".to_owned()),
                stroke_width: Some(f32::NAN),
                radius: Some(f32::NAN),
            },
            CanvasOp::Line {
                x1: f32::NAN,
                y1: 0.0,
                x2: 10.0,
                y2: f32::INFINITY,
                stroke: "accent".to_owned(),
                stroke_width: Some(f32::NAN),
            },
            CanvasOp::Text {
                x: f32::NAN,
                y: f32::INFINITY,
                text: "bad".to_owned(),
                color: None,
                font_size: Some(f32::NAN),
                font_family: None,
                align: TextAlign::Left,
            },
        ],
    }
}

fn hostile_tree() -> ViewNode {
    ViewNode::Col {
        props: NodeProps {
            style: hostile_style(),
            events: ActionBinding::default(),
        },
        children: vec![
            ViewNode::Slider {
                props: NodeProps {
                    style: NodeStyle {
                        width: Some(f32::NAN),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding::default(),
                },
                label: Some("NaN Slider".to_owned()),
                min: f64::NAN,
                max: f64::INFINITY,
                step: Some(f64::NAN),
                value: f64::NAN,
                unit: Some("%".to_owned()),
                ticks: Vec::new(),
                muted: false,
                disabled: false,
                on_change: None,
                on_commit: None,
            },
            ViewNode::Progress {
                props: NodeProps::default(),
                fraction: f32::NAN,
                tick: Some(f32::INFINITY),
                pulsing: true,
                striped: false,
                height: Some(f32::NAN),
                color: None,
                track_color: None,
            },
            ViewNode::NumberField {
                props: NodeProps::default(),
                label: Some("NaN Number".to_owned()),
                value: f64::NAN,
                min: Some(f64::NAN),
                max: Some(f64::INFINITY),
                step: Some(f64::NAN),
                unit: None,
                disabled: false,
                on_change: None,
                on_commit: None,
            },
            ViewNode::Progress {
                props: NodeProps::default(),
                fraction: 0.5,
                tick: Some(f32::NAN),
                pulsing: false,
                striped: true,
                height: Some(f32::INFINITY),
                color: None,
                track_color: None,
            },
            hostile_canvas(),
        ],
    }
}

#[test]
fn non_finite_floats_in_view_node_render_without_panicking() {
    let sink = Arc::new(RecordingSink::default());

    let hostile_tree = hostile_tree();

    let state = TestRuntimeState {
        tree: Some(hostile_tree),
        sink: Arc::clone(&sink),
        actions: Vec::new(),
    };
    let mut rt = CpuPanelRuntime::new(
        "test-nan-safety",
        state,
        |s: &TestRuntimeState, _cx| {
            let look = KylverLook::default();
            let ctx = RenderViewCtx::panel(
                &look,
                "hostile",
                Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
            );
            s.tree.as_ref().map_or_else(el, |node| {
                render_view_node_for::<TestRuntimeState>(node, &ctx)
            })
        },
        (320.0, 240.0),
        1.0,
    )
    .expect("create nan safety runtime");
    let _ = rt
        .step_frame(0.0, Default::default())
        .expect("hostile NaN/Inf ViewNode tree must step without panicking");
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("second frame must also step without panicking");
}

#[test]
fn stripe_shape_returns_immediately_for_non_finite_dimensions() {
    for (w, h) in [
        (f32::INFINITY, 6.0),
        (10.0, f32::INFINITY),
        (f32::NAN, 6.0),
        (10.0, f32::NAN),
        (f32::NEG_INFINITY, 6.0),
        (0.0, 6.0),
        (10.0, 0.0),
    ] {
        let shape = super::super::progress::stripe_shape(w, h, rune::Color::WHITE);
        let _ = shape;
    }
}
