// SPDX-License-Identifier: MIT

use std::sync::mpsc;

use super::*;

#[test]
fn surface_enums_map_to_protocol_wire_values() {
    for (layer, value) in [
        (SurfaceLayer::Background, 0),
        (SurfaceLayer::Bottom, 1),
        (SurfaceLayer::Bar, 2),
        (SurfaceLayer::Top, 3),
        (SurfaceLayer::Overlay, 4),
    ] {
        assert_eq!(layer.to_protocol() as u32, value, "{layer:?}");
    }
    for (role, value) in [
        (PanelRole::Bar, 0),
        (PanelRole::Launcher, 1),
        (PanelRole::Panel, 2),
        (PanelRole::Modal, 3),
        (PanelRole::Hud, 4),
        (PanelRole::Notification, 5),
        (PanelRole::Desktop, 6),
    ] {
        assert_eq!(role.to_protocol() as u32, value, "{role:?}");
    }
    for (mode, value) in [
        (KeyboardMode::None, 0),
        (KeyboardMode::OnDemand, 1),
        (KeyboardMode::Exclusive, 2),
    ] {
        assert_eq!(mode.to_protocol() as u32, value, "{mode:?}");
    }
    assert!(!KeyboardMode::None.takes_keys());
    assert!(KeyboardMode::OnDemand.takes_keys());
    assert!(KeyboardMode::Exclusive.takes_keys());

    for (edge, value) in [
        (BarEdge::Top, 1),
        (BarEdge::Bottom, 2),
        (BarEdge::Left, 3),
        (BarEdge::Right, 4),
    ] {
        assert_eq!(bar_edge_to_protocol(edge) as u32, value, "{edge:?}");
    }
    assert_eq!(parse_bar_edge("TOP"), Some(BarEdge::Top));
    assert_eq!(parse_bar_edge("left"), Some(BarEdge::Left));
    assert_eq!(parse_bar_edge("invalid"), None);
}

#[test]
fn bar_placement_resolves_docked_and_floating_geometry() {
    let top_bar = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 32.0);
    assert_eq!(
        top_bar.resolve_geometry((1920.0, 1080.0), false),
        LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 32.0,
        }
    );
    assert_eq!(
        top_bar.resolve_geometry((1920.0, 1080.0), true),
        LogicalRect {
            x: 8.0,
            y: 6.0,
            width: 1904.0,
            height: 32.0,
        }
    );

    let right_bar = SurfaceSpec::bar("bar:DP-2", BarEdge::Right, 40.0);
    assert_eq!(
        right_bar.resolve_geometry((1920.0, 1080.0), false),
        LogicalRect {
            x: 1880.0,
            y: 0.0,
            width: 40.0,
            height: 1080.0,
        }
    );
}

fn assert_rect_within_output(rect: LogicalRect, mon_w: f32, mon_h: f32) {
    for (field, value) in [
        ("x", rect.x),
        ("y", rect.y),
        ("width", rect.width),
        ("height", rect.height),
    ] {
        assert!(value.is_finite(), "{field} must be finite: {rect:?}");
    }
    for (field, value) in [("x", rect.x), ("y", rect.y)] {
        assert!(
            !value.is_sign_negative(),
            "{field} must not be negative: {rect:?}"
        );
    }
    for (field, value) in [("width", rect.width), ("height", rect.height)] {
        assert!(value > 0.0, "{field} must be positive: {rect:?}");
    }
    assert!(
        rect.x + rect.width <= mon_w,
        "rect overflows width {mon_w}: {rect:?}"
    );
    assert!(
        rect.y + rect.height <= mon_h,
        "rect overflows height {mon_h}: {rect:?}"
    );
}

#[test]
fn bar_placement_clamps_excessive_floating_margins_across_all_edges() {
    let output = (200.0, 100.0);

    for (edge, y) in [(BarEdge::Top, 70.0), (BarEdge::Bottom, 0.0)] {
        let rect = SurfacePlacement::Bar {
            edge,
            thickness: 30.0,
            floating_margin_x: 150.0,
            floating_margin_y: 90.0,
        }
        .resolve_rect(output, true);
        assert_eq!(rect, LogicalRect::from_array([99.5, y, 1.0, 30.0]));
        assert_rect_within_output(rect, output.0, output.1);
    }
    for (edge, x) in [(BarEdge::Left, 160.0), (BarEdge::Right, 0.0)] {
        let rect = SurfacePlacement::Bar {
            edge,
            thickness: 40.0,
            floating_margin_x: 180.0,
            floating_margin_y: 80.0,
        }
        .resolve_rect(output, true);
        assert_eq!(rect, LogicalRect::from_array([x, 49.5, 40.0, 1.0]));
        assert_rect_within_output(rect, output.0, output.1);
    }

    for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
        let huge = SurfacePlacement::Bar {
            edge,
            thickness: 32.0,
            floating_margin_x: f32::MAX,
            floating_margin_y: f32::MAX,
        }
        .resolve_rect(output, true);
        assert_rect_within_output(huge, output.0, output.1);
    }
}

#[test]
fn bar_placement_sanitizes_negative_and_non_finite_inputs_and_tiny_monitors() {
    let edges = [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right];

    for edge in edges {
        // Negative margins (including -0.0) are treated identically to 0.0.
        let docked = SurfacePlacement::Bar {
            edge,
            thickness: 32.0,
            floating_margin_x: 0.0,
            floating_margin_y: 0.0,
        }
        .resolve_rect((1280.0, 720.0), false);

        for (mx, my) in [(-12.0, -8.0), (-0.0, -0.0)] {
            let resolved = SurfacePlacement::Bar {
                edge,
                thickness: 32.0,
                floating_margin_x: mx,
                floating_margin_y: my,
            }
            .resolve_rect((1280.0, 720.0), true);
            assert_eq!(resolved, docked);
            assert_rect_within_output(resolved, 1280.0, 720.0);
        }

        // Non-finite margins, thickness, and output sizes stay bounded within fallback output.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0] {
            let resolved = SurfacePlacement::Bar {
                edge,
                thickness: bad,
                floating_margin_x: bad,
                floating_margin_y: bad,
            }
            .resolve_rect((bad, bad), true);
            assert_rect_within_output(resolved, DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT);
        }

        // Tiny monitors where thickness exceeds output dimensions.
        for tiny in [(20.0, 20.0), (1.0, 1.0)] {
            for floating in [false, true] {
                let resolved = SurfacePlacement::Bar {
                    edge,
                    thickness: 48.0,
                    floating_margin_x: 12.0,
                    floating_margin_y: 12.0,
                }
                .resolve_rect(tiny, floating);
                assert_rect_within_output(resolved, tiny.0, tiny.1);
            }
        }
    }
}

#[test]
fn shell_dispatcher_forwards_actions_via_mpsc_and_calloop() {
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    dispatcher.dispatch(ShellAction::SwitchWorkspace(3));
    dispatcher.dispatch(ShellAction::CycleLayout);
    dispatcher.dispatch(ShellAction::LaunchApp {
        program: "foot".to_owned(),
        args: vec!["--title".to_owned(), "Shell".to_owned()],
        terminal: false,
        desktop_id: Some("foot".to_owned()),
    });
    dispatcher.dispatch(ShellAction::Quit);

    assert_eq!(
        rx.recv().expect("action 1"),
        ShellAction::SwitchWorkspace(3)
    );
    assert_eq!(rx.recv().expect("action 2"), ShellAction::CycleLayout);
    let launch = rx.recv().expect("action 3");
    assert_eq!(
        launch,
        ShellAction::LaunchApp {
            program: "foot".to_owned(),
            args: vec!["--title".to_owned(), "Shell".to_owned()],
            terminal: false,
            desktop_id: Some("foot".to_owned()),
        }
    );
    assert_eq!(rx.recv().expect("action 4"), ShellAction::Quit);

    let (calloop_tx, calloop_rx) = calloop::channel::channel();
    let calloop_disp = ShellDispatcher::from_calloop(calloop_tx);
    calloop_disp.dispatch(ShellAction::ToggleLauncher(Some("apps".to_owned())));
    assert_eq!(
        calloop_rx.try_recv().expect("calloop action"),
        ShellAction::ToggleLauncher(Some("apps".to_owned()))
    );
}

fn assert_tooltip_identity(spec: &SurfaceSpec) {
    assert_eq!(spec.panel_id, TOOLTIP_SURFACE_ID);
    assert_eq!(spec.panel_id, "bar-tooltip");
    assert_eq!(spec.role, PanelRole::Hud);
}

fn assert_passive_overlay(spec: &SurfaceSpec) {
    assert_eq!(spec.layer, SurfaceLayer::Overlay);
    assert_eq!(spec.keyboard_mode, KeyboardMode::None);
    assert!(!spec.initially_visible);
}

#[test]
fn tooltip_surface_spec_and_shell_action_helpers_match_contract() {
    let spec = SurfaceSpec::tooltip();
    assert_tooltip_identity(&spec);
    assert_passive_overlay(&spec);
    assert_eq!(spec.glass_blur_px, 0);
    assert_eq!(spec.glass_opacity_u8, 255);
    assert!(spec.exclusive_zone.is_none());
    assert_modal_actions();
}

fn assert_modal_actions() {
    assert_eq!(
        ShellAction::open_modal("kylver.clipboard"),
        ShellAction::OpenModal {
            modal_id: "kylver.clipboard".to_owned(),
            args: serde_json::json!({}),
        }
    );
    assert_eq!(
        ShellAction::open_modal_with_args("menu.confirm", serde_json::json!({"action": "reboot"})),
        ShellAction::OpenModal {
            modal_id: "menu.confirm".to_owned(),
            args: serde_json::json!({"action": "reboot"}),
        }
    );
}
