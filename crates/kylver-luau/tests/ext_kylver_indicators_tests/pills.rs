//! Layout and styling checks for the indicator bar.

use kylver_luau::{ExtensionManager, MonitorCtx, NodeProps, SpringSpec, ViewNode};

use super::EXT_ID;

pub(super) fn horizontal_ctx() -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        reduce_motion: false,
        ..MonitorCtx::default()
    }
}

pub(super) fn vertical_ctx() -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        bar_position: "left".to_owned(),
        vertical: true,
        reduce_motion: false,
        ..MonitorCtx::default()
    }
}

pub(super) fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Dot { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if key == Some(target_key) {
        return Some(node);
    }
    let children: &[ViewNode] = match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => children,
        _ => &[],
    };
    for child in children {
        if let Some(found) = find_node_by_key(child, target_key) {
            return Some(found);
        }
    }
    None
}

pub(super) fn collect_bar_buttons<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    match node {
        ViewNode::BarIconButton { .. } => out.push(node),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for child in children {
                collect_bar_buttons(child, out);
            }
        }
        _ => {}
    }
}

pub(super) fn assert_orientation(root: &ViewNode, expect_vertical: bool) {
    if expect_vertical {
        assert!(
            matches!(root, ViewNode::Col { .. }),
            "vertical bar must render root as ViewNode::Col, got {root:?}"
        );
        assert!(
            matches!(
                find_node_by_key(root, "indicators.active_block"),
                Some(ViewNode::Col { .. })
            ),
            "vertical active_block must be ViewNode::Col"
        );
    } else {
        assert!(
            matches!(root, ViewNode::Row { .. }),
            "horizontal bar must render root as ViewNode::Row, got {root:?}"
        );
        assert!(
            matches!(
                find_node_by_key(root, "indicators.active_block"),
                Some(ViewNode::Row { .. })
            ),
            "horizontal active_block must be ViewNode::Row"
        );
    }
}

fn assert_clickable(props: &NodeProps, tooltip: &str) {
    assert_eq!(props.events.tooltip.as_deref(), Some(tooltip));
    assert!(props.events.on_press.is_some());
}

pub(super) fn assert_active_toggles(root: &ViewNode) {
    let Some(ViewNode::BarIconButton {
        glyph,
        active,
        opacity,
        props,
        ..
    }) = find_node_by_key(root, "indicator.stay_awake")
    else {
        panic!("missing indicator.stay_awake BarIconButton");
    };
    assert_eq!(glyph.as_deref(), Some("\u{ef59}"));
    assert!(*active);
    assert!(
        matches!(opacity, Some(op) if (*op - 1.0).abs() < 1e-4),
        "expected opacity 1.0, got {opacity:?}"
    );
    assert_clickable(props, "Stay Awake: On");

    for (key, icon, tooltip) in [
        ("indicator.dnd", "\u{f009b}", "Do Not Disturb: On"),
        ("indicator.night_light", "\u{f050e}", "Night Light (4000K)"),
    ] {
        let Some(ViewNode::BarIconButton {
            glyph,
            active,
            props,
            ..
        }) = find_node_by_key(root, key)
        else {
            panic!("missing {key} BarIconButton");
        };
        assert_eq!(glyph.as_deref(), Some(icon));
        assert!(*active);
        assert_clickable(props, tooltip);
    }
}

pub(super) fn assert_recording_pill(root: &ViewNode) {
    assert!(
        matches!(
            find_node_by_key(root, "indicator.screen_recording"),
            Some(ViewNode::Stack { .. })
        ),
        "active screen_recording must render inside a ViewNode::Stack"
    );
    let Some(ViewNode::Dot { fill, .. }) =
        find_node_by_key(root, "indicator.screen_recording.mic_pulse")
    else {
        panic!("missing mic_pulse Dot");
    };
    assert_eq!(fill.as_deref(), Some("urgent"));
    let Some(ViewNode::BarIconButton {
        glyph,
        color,
        active,
        props,
        ..
    }) = find_node_by_key(root, "indicator.screen_recording.btn")
    else {
        panic!("missing screen_recording button");
    };
    assert_eq!(glyph.as_deref(), Some("\u{f0ec2}"));
    assert_eq!(color.as_deref(), Some("urgent"));
    assert!(*active);
    assert_clickable(props, "Recording screen (click to stop)");
}

pub(super) fn assert_caps_lock_pill(root: &ViewNode, expect_vertical: bool) {
    let Some(ViewNode::BarIconButton {
        glyph,
        label,
        color,
        active,
        props,
        ..
    }) = find_node_by_key(root, "indicator.caps_lock")
    else {
        panic!("missing indicator.caps_lock BarIconButton");
    };
    assert_eq!(glyph.as_deref(), Some("\u{f0a9b}"));
    assert_eq!(color.as_deref(), Some("urgent"));
    assert!(*active);
    assert_caps_lock_events(props);
    if expect_vertical {
        assert!(label.is_none());
    } else {
        assert_eq!(label.as_deref(), Some("CAPS"));
    }
}

fn assert_caps_lock_events(props: &NodeProps) {
    assert_eq!(props.events.tooltip.as_deref(), Some("Caps Lock: On"));
    assert!(
        props.events.on_press.is_none(),
        "caps_lock pill must NOT have an on_press action"
    );
}

pub(super) struct MicPulse {
    pub(super) normalized: f64,
    pub(super) expected_diameter: f32,
}

impl MicPulse {
    pub(super) fn check_default_motion(&self, mgr: &mut ExtensionManager) {
        let Self {
            normalized,
            expected_diameter,
        } = *self;
        let Some(root) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
            panic!("expected recording ViewNode");
        };
        let Some(ViewNode::Dot {
            diameter,
            fill,
            props,
            ..
        }) = find_node_by_key(&root, "indicator.screen_recording.mic_pulse")
        else {
            panic!("missing indicator.screen_recording.mic_pulse Dot");
        };
        assert!(
            (*diameter - expected_diameter).abs() < 1e-4,
            "normalized={normalized}: expected diameter {expected_diameter}, got {diameter}"
        );
        self.assert_centered(props);
        assert_eq!(fill.as_deref(), Some("urgent"));
        assert_eq!(
            props.style.motion,
            Some(SpringSpec::Preset("snap".to_owned())),
            "default motion must be snap"
        );
    }

    fn assert_centered(&self, props: &NodeProps) {
        let Self {
            normalized,
            expected_diameter,
        } = *self;
        let expected_offset = (21.0 - expected_diameter) / 2.0;
        assert!(
            matches!(props.style.x, Some(x) if (x - expected_offset).abs() < 1e-4),
            "normalized={normalized}: expected mic_pulse x={expected_offset}, got {:?}",
            props.style.x
        );
        assert!(
            matches!(props.style.y, Some(y) if (y - expected_offset).abs() < 1e-4),
            "normalized={normalized}: expected mic_pulse y={expected_offset}, got {:?}",
            props.style.y
        );
    }

    pub(super) fn check_reduced_motion(&self, mgr: &mut ExtensionManager) {
        let reduced_ctx = MonitorCtx {
            reduce_motion: true,
            ..horizontal_ctx()
        };
        let Some(reduced_root) = mgr.render_bar(EXT_ID, &reduced_ctx) else {
            panic!("expected recording ViewNode under reduce_motion");
        };
        let Some(ViewNode::Dot {
            diameter: reduced_diameter,
            props: reduced_props,
            ..
        }) = find_node_by_key(&reduced_root, "indicator.screen_recording.mic_pulse")
        else {
            panic!("missing mic_pulse Dot under reduce_motion");
        };
        assert!((*reduced_diameter - self.expected_diameter).abs() < 1e-4);
        self.assert_centered(reduced_props);
        assert_eq!(
            reduced_props.style.motion,
            Some(SpringSpec::Preset("none".to_owned())),
            "reduce_motion must disable spring motion on mic_pulse dot"
        );
    }
}
