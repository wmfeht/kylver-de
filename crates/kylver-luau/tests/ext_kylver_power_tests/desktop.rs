// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_horizontal_icon(mgr: &mut ExtensionManager) {
    let horiz_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        bar_thickness: 30.0,
        ..MonitorCtx::default()
    };
    let Some(horiz_bar) = mgr.render_bar("kylver.power", &horiz_ctx) else {
        panic!(
            "desktop without battery or power-profiles-daemon must still render horizontal bar icon"
        );
    };
    assert!(
        matches!(
            &horiz_bar,
            ViewNode::BarIconButton {
                props,
                glyph: Some(glyph),
                ..
            } if props.events.key.as_deref() == Some("power_bar_btn")
                && glyph == "󰐥"
                && props.events.tooltip.as_deref() == Some("Power & Session")
                && props
                    .events
                    .on_press
                    .as_ref()
                    .is_some_and(|a| a.handler == "toggle_panel")
        ),
        "expected horizontal desktop power icon button (󰐥), got {horiz_bar:?}"
    );
}

pub(super) fn assert_vertical_icon(mgr: &mut ExtensionManager) {
    let vert_ctx = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        bar_position: "left".to_owned(),
        vertical: true,
        bar_thickness: 34.0,
        ..MonitorCtx::default()
    };
    let Some(vert_bar) = mgr.render_bar("kylver.power", &vert_ctx) else {
        panic!(
            "desktop without battery or power-profiles-daemon must still render vertical bar icon"
        );
    };
    assert!(
        matches!(
            &vert_bar,
            ViewNode::BarIconButton {
                props,
                glyph: Some(glyph),
                ..
            } if props.events.key.as_deref() == Some("power_bar_btn")
                && glyph == "󰐥"
                && props.events.tooltip.as_deref() == Some("Power & Session")
                && props.style.width == Some(34.0)
                && props
                    .events
                    .on_press
                    .as_ref()
                    .is_some_and(|a| a.handler == "toggle_panel")
        ),
        "expected vertical desktop power icon button (󰐥, width=34), got {vert_bar:?}"
    );
}
