// SPDX-License-Identifier: MIT

use super::*;
use crate::BarEdge;
use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};

fn scaled_outputs() -> CompositorSnapshot {
    CompositorSnapshot {
        outputs: vec![
            OutputSummary {
                name: "DP-1".into(),
                width: 2560,
                height: 1440,
                scale_120: 120,
                ..OutputSummary::default()
            },
            OutputSummary {
                name: "DP-2".into(),
                width: 1200,
                height: 900,
                scale_120: 180,
                focused: true,
                ..OutputSummary::default()
            },
        ],
        ..CompositorSnapshot::default()
    }
}

#[test]
fn floating_bar_popup_uses_focused_output_scale_anchor_and_zone() {
    let (bridge, hub, _rx) = make_bridge();
    let anchors = Arc::new(BarAnchorRegistry::new());
    let bridge = bridge.with_bar_anchors(anchors.clone());
    hub.update_compositor_snapshot(scaled_outputs());
    let mut cfg = hub.snapshot().config;
    cfg.bar.position = BarEdge::Right;
    cfg.bar.floating = true;
    hub.set_config(cfg);
    for (id, name, clearance, y) in [(1, "DP-1", 42, 1200.0), (2, "DP-2", 60, 300.0)] {
        anchors.set_bar_zone(name, Some((BarEdge::Right, clearance)));
        anchors.record(crate::overlay_host::BarWidgetAnchor {
            owner_id: "clock".into(),
            monitor_name: name.into(),
            monitor_global_id: Some(id),
            section: BarSection::Right,
            order: 0,
            rect: LogicalRect::from_array([730.0, y, 32.0, 30.0]),
            has_panel: true,
        });
    }
    bridge
        .ui_command(
            "clock",
            UiCommand::OpenPanel {
                panel_id: None,
                monitor: Some("DP-1".into()),
            },
        )
        .expect("open");
    let popups = bridge.popups().lock().expect("popup");
    let kind = &popups.active().expect("active popup").kind;
    assert_eq!(kind.monitor_global_id(), Some(2));
    assert_eq!(kind.bar_geometry(), (BarEdge::Right, 60.0, (800.0, 600.0)));
    assert_eq!(kind.card_rect().to_array(), [372.0, 105.0, 360.0, 420.0]);
}
