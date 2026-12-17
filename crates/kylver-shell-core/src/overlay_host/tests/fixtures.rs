// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn clock_anchor(monitor: &str, id: u32, x: f32, width: f32) -> BarWidgetAnchor {
    BarWidgetAnchor {
        owner_id: "clock".to_owned(),
        monitor_name: monitor.to_owned(),
        monitor_global_id: Some(id),
        section: BarSection::Center,
        order: 0,
        rect: LogicalRect::from_array([x, 0.0, width, 30.0]),
        has_panel: true,
    }
}

fn panel_target(owner: &str, order: usize, x: f32) -> BarHitTarget {
    BarHitTarget {
        owner_id: owner.to_owned(),
        section: BarSection::Right,
        order,
        rect: LogicalRect::from_array([x, 0.0, 40.0, 30.0]),
        monitor_global_id: Some(1),
        has_panel: true,
    }
}

pub(super) fn open_network_panel(coord: &mut PopupCoordinator, t0: Instant) {
    coord.register_bar_target(panel_target("network", 0, 1700.0));
    coord.register_bar_target(panel_target("audio", 1, 1750.0));
    let panel_spec = KeyboardPanelSpec {
        owner_id: "network".to_owned(),
        panel_id: "panel:network".to_owned(),
        section: BarSection::Right,
        anchor_rect: LogicalRect::from_array([1700.0, 0.0, 40.0, 30.0]),
        card_size: (320.0, 360.0),
        bar_edge: BarEdge::Top,
        bar_thickness: 30.0,
        gaps_out: 8.0,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(1),
        focus_prime_duration: FOCUS_PRIME_DURATION,
    };

    let tr = coord.request_popout(PopoutKind::KeyboardPanel(panel_spec), true, t0);
    assert!(matches!(tr, PopoutTransition::Opened { .. }));
    assert_eq!(coord.active_popout_owner(), Some("network"));
    assert_eq!(
        coord.active().expect("active").active_keyboard_mode(),
        KeyboardMode::Exclusive
    );
}

pub(super) fn request_audio_card(coord: &mut PopupCoordinator, now: Instant) -> PopoutTransition {
    coord.request_anchored_card(
        "audio",
        LogicalRect::from_array([1750.0, 0.0, 40.0, 30.0]),
        (280.0, 200.0),
        (1920.0, 1080.0),
        Some(1),
        now,
    )
}

pub(super) fn workspace_tooltip(owner: &str, text: &str, x: f32) -> TooltipRequest {
    TooltipRequest {
        owner_id: owner.to_owned(),
        text: text.to_owned(),
        anchor_rect: LogicalRect::from_array([x, 0.0, 28.0, 30.0]),
        bar_edge: BarEdge::Top,
        is_panel: false,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(1),
    }
}
