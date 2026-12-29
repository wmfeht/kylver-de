// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn floating_bar_publishes_occupied_span_and_releases_it_live() {
    for (edge, plain, raised) in [
        (BarEdge::Top, 38, 48),
        (BarEdge::Bottom, 38, 48),
        (BarEdge::Left, 44, 54),
        (BarEdge::Right, 44, 54),
    ] {
        check_bar_reservations(edge, plain, raised);
    }
}

fn check_bar_reservations(edge: BarEdge, plain: u32, raised: u32) {
    let mut cutouts = DisplayCutouts::empty();
    cutouts.insert(NotchSpec {
        connector: "DP-1".to_owned(),
        height: 40.25,
        width: 180.0,
        edge,
        notch_floor: None,
    });
    let (mut host, records) = new_test_host(cutouts);
    let mut config = host.hub.snapshot().config;
    config.bar.display_cutouts_enabled = true;
    host.hub.set_config(config.clone());
    host.apply_service_snapshot(Arc::new(host.hub.snapshot()));
    host.bar_factory = Some(Box::new(move |_, _| {
        let mut spec = SurfaceSpec::bar("bar:DP-1", edge, 30.25);
        spec.placement = crate::SurfacePlacement::Bar {
            edge,
            thickness: 30.25,
            floating_margin_x: 13.25,
            floating_margin_y: 7.25,
        };
        Ok(build_mock_panel(spec, "bar"))
    }));
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        1, "DP-1", 1920.0, 1080.0, 1.0, 60_000,
    )));
    config.bar.position = edge;
    config.bar.floating = true;
    host.hub.set_config(config.clone());
    host.apply_service_snapshot(Arc::new(host.hub.snapshot()));
    assert_eq!(host.bar_anchors.bar_zone("DP-1"), Some((edge, raised)));
    host.handle_bar_command("hide");
    assert_eq!(host.bar_anchors.bar_zone("DP-1"), None);
    host.handle_bar_command("show");
    config.bar.display_cutouts_enabled = false;
    host.hub.set_config(config.clone());
    host.apply_service_snapshot(Arc::new(host.hub.snapshot()));
    config.bar.floating = false;
    host.hub.set_config(config);
    host.apply_service_snapshot(Arc::new(host.hub.snapshot()));

    let zones: Vec<_> = records
        .lock()
        .expect("records")
        .exclusive_zones
        .iter()
        .map(|(_, z)| *z)
        .collect();
    assert_eq!(
        zones,
        [
            Some(41),
            Some(raised),
            None,
            Some(raised),
            Some(plain),
            Some(31)
        ]
        .map(|size| size.map(|px| (edge, px)))
    );
}

#[test]
fn compute_panel_rect_preserves_floating_margins_on_bottom_and_right_bars_with_cutouts() {
    let mut cutouts = DisplayCutouts::empty();
    cutouts.insert(NotchSpec {
        connector: "eDP-1".to_owned(),
        height: 40.0,
        width: 180.0,
        edge: BarEdge::Bottom,
        notch_floor: None,
    });
    cutouts.insert(NotchSpec {
        connector: "eDP-2".to_owned(),
        height: 44.0,
        width: 180.0,
        edge: BarEdge::Right,
        notch_floor: None,
    });
    let (mut host, _records) = new_test_host(cutouts);
    let mut config = host.hub.snapshot().config;
    config.bar.display_cutouts_enabled = true;
    host.hub.set_config(config);
    host.apply_service_snapshot(Arc::new(host.hub.snapshot()));

    // Floating bottom bar on an output WITHOUT cutout keeps its outer floating_margin_y (6px).
    let dp1 = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    check_bottom(&host, &dp1);
    check_right(&host, &dp1);
}

fn check_bottom(host: &TestHost, dp1: &OutputInfo) {
    let bottom_bar = build_mock_panel(
        SurfaceSpec::bar("bar:DP-1", BarEdge::Bottom, 30.0),
        "bottom",
    );
    let rect_no_cutout = host.compute_panel_rect(
        &*bottom_bar,
        Some(dp1),
        PanelLayout {
            output_size: (1920.0, 1080.0),
            floating: true,
        },
    );
    assert_eq!(
        rect_no_cutout,
        LogicalRect {
            x: 8.0,
            y: 1080.0 - 30.0 - 6.0,
            width: 1904.0,
            height: 30.0,
        }
    );

    // Floating bottom bar on eDP-1 (40px bottom cutout) grows by +10px inward while keeping 6px outer margin.
    let edp1 = OutputInfo::new(2, "eDP-1", 1920.0, 1080.0, 1.0, 60_000);
    let rect_with_cutout = host.compute_panel_rect(
        &*bottom_bar,
        Some(&edp1),
        PanelLayout {
            output_size: (1920.0, 1080.0),
            floating: true,
        },
    );
    assert_eq!(
        rect_with_cutout,
        LogicalRect {
            x: 8.0,
            y: 1080.0 - 40.0 - 6.0,
            width: 1904.0,
            height: 40.0,
        }
    );
}

fn check_right(host: &TestHost, dp1: &OutputInfo) {
    // Floating right bar without cutout keeps outer floating_margin_x (8px); with 44px cutout grows inward by +12px.
    let right_bar = build_mock_panel(
        SurfaceSpec::bar("bar:DP-1-r", BarEdge::Right, 32.0),
        "right",
    );
    let right_no_cutout = host.compute_panel_rect(
        &*right_bar,
        Some(dp1),
        PanelLayout {
            output_size: (1920.0, 1080.0),
            floating: true,
        },
    );
    assert_eq!(
        right_no_cutout,
        LogicalRect {
            x: 1920.0 - 32.0 - 8.0,
            y: 6.0,
            width: 32.0,
            height: 1068.0,
        }
    );
    let edp2 = OutputInfo::new(3, "eDP-2", 1920.0, 1080.0, 1.0, 60_000);
    let right_with_cutout = host.compute_panel_rect(
        &*right_bar,
        Some(&edp2),
        PanelLayout {
            output_size: (1920.0, 1080.0),
            floating: true,
        },
    );
    assert_eq!(
        right_with_cutout,
        LogicalRect {
            x: 1920.0 - 44.0 - 8.0,
            y: 6.0,
            width: 44.0,
            height: 1068.0,
        }
    );
}

fn integer_scale_estimate() -> OutputInfo {
    OutputInfo::new(7, "HDMI-A-1", 1920.0, 1080.0, 2.0, 120_000)
}

fn configure_hdmi_at_1_5x(host: &mut HostRuntime<MockHostTransport>) {
    host.handle_panel_configure(
        "bar:HDMI-A-1",
        None,
        PanelConfigure {
            width: 2560,
            height: 1440,
            scale_120: 180,
            output_name: "HDMI-A-1",
        },
    );
}

fn bar_output(host: &HostRuntime<MockHostTransport>) -> (f32, f32, f32) {
    let out = host.panels["bar:HDMI-A-1"]
        .output
        .as_ref()
        .expect("bar output");
    (out.logical_width, out.logical_height, out.scale)
}

#[test]
fn fractional_configure_survives_later_integer_scale_output_updates() {
    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    host.handle_output_change(OutputChangeEvent::Added(integer_scale_estimate()));
    configure_hdmi_at_1_5x(&mut host);
    assert_eq!(bar_output(&host), (2560.0, 1440.0, 1.5));

    // The wl_output update for the same scale change arrives after the configure.
    host.handle_output_change(OutputChangeEvent::Updated(integer_scale_estimate()));
    assert_eq!(bar_output(&host), (2560.0, 1440.0, 1.5));
    let table = host.outputs.get(&7).expect("output table entry");
    assert_eq!((table.logical_width, table.scale), (2560.0, 1.5));
}

#[test]
fn bars_remounted_after_hotplug_drop_stale_configured_geometry() {
    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    host.handle_output_change(OutputChangeEvent::Added(integer_scale_estimate()));
    configure_hdmi_at_1_5x(&mut host);
    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 7,
        connector_name: "HDMI-A-1".into(),
    });
    // A different display on the same connector, before its first configure.
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        8, "HDMI-A-1", 1920.0, 1080.0, 1.0, 60_000,
    )));
    assert_eq!(bar_output(&host), (1920.0, 1080.0, 1.0));
}

#[test]
fn late_global_remove_preserves_replacement_outputs_configured_geometry() {
    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    host.handle_output_change(OutputChangeEvent::Added(integer_scale_estimate()));
    // Replacement global appears and is configured before the old global is removed.
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        8, "HDMI-A-1", 1920.0, 1080.0, 2.0, 120_000,
    )));
    configure_hdmi_at_1_5x(&mut host);
    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 7,
        connector_name: "HDMI-A-1".into(),
    });
    host.handle_output_change(OutputChangeEvent::Updated(OutputInfo::new(
        8, "HDMI-A-1", 1920.0, 1080.0, 2.0, 120_000,
    )));
    let table = host.outputs.get(&8).expect("replacement output");
    assert_eq!((table.logical_width, table.scale), (2560.0, 1.5));
}
