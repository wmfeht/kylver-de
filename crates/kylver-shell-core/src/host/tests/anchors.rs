// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn fallback_bar_tooltip_anchor_ignores_shadow_bleed_surface_inflation_on_top_and_bottom() {
    use std::time::Duration;

    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let hub = ServiceHub::offline();
    let dp1 = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);

    for (edge, margin) in [
        (BarEdge::Top, 0.0),
        (BarEdge::Bottom, 0.0),
        (BarEdge::Top, 12.0),
        (BarEdge::Bottom, 12.0),
    ] {
        let mut cfg = hub.snapshot().config;
        cfg.bar.position = edge;
        cfg.bar.floating = margin > 0.0;
        cfg.bar.floating_margin_y = margin;
        hub.set_config(cfg);

        let (mut host, _records) =
            new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));
        host.handle_output_change(OutputChangeEvent::Added(dp1.clone()));
        mount_bleed_panels(&mut host, edge, &dp1, margin);
        // Confirm the mounted bar's surface really is bleed-inflated to 76px.
        assert_eq!(host.panels["bar:DP-1"].logical_size.1, 76.0);

        // Trigger a fallback bar tooltip (no recorded BarAnchorRegistry entry).
        let t0 = std::time::Instant::now();
        host.handle_show_tooltip_at(
            ShowTooltipParams {
                owner: "kylver.clock".to_owned(),
                text: "12:00 PM".to_owned(),
                anchor_rect: None,
                monitor_name: Some("DP-1".to_owned()),
                monitor_global_id: Some(1),
                is_panel: false,
            },
            t0,
        );
        let cmd = host.tooltips.tick(t0 + Duration::from_secs(1));
        host.apply_tooltip_command(cmd);

        let req = host
            .tooltips
            .visible_request()
            .expect("fallback tooltip must become visible");
        assert_eq!(
            req.anchor_rect.height, 30.0,
            "edge={edge:?}: fallback tooltip anchor height must use visible 30px bar thickness, not 76px bleed"
        );
        match edge {
            BarEdge::Top => {
                assert_eq!(
                    req.anchor_rect.y, margin,
                    "Top bar fallback anchor must start at the outer margin"
                );
            }
            BarEdge::Bottom => {
                assert_eq!(
                    req.anchor_rect.y,
                    1080.0 - margin - 30.0,
                    "Bottom bar fallback anchor must ignore bleed and count the margin once"
                );
            }
            _ => unreachable!(),
        }
    }
}

fn mount_bleed_panels(host: &mut TestHost, edge: BarEdge, dp1: &OutputInfo, margin: f32) {
    // Mount a bar whose surface geometry is expanded by 46px of transparent shadow bleed
    // (`height = 30 + 46 = 76px`) while reserving just the chrome and outer margin.
    let mut bar_spec = SurfaceSpec::bar("bar:DP-1", edge, 30.0);
    bar_spec.exclusive_zone = Some((edge, 30));
    let bar_driver = RunePanelComponent::new(
        bar_spec,
        edge,
        |_edge: &BarEdge, _cx: &mut rune::Cx<BarEdge>| rune::el().w_full().h_full(),
    )
    .expect("create bleed bar")
    .with_geometry_fn(|e, _spec, output_size, _floating| match *e {
        BarEdge::Top => LogicalRect {
            x: 0.0,
            y: 0.0,
            width: output_size.0,
            height: 76.0,
        },
        BarEdge::Bottom => LogicalRect {
            x: 0.0,
            y: output_size.1 - 76.0,
            width: output_size.0,
            height: 76.0,
        },
        _ => unreachable!(),
    })
    .with_exclusive_zone_fn(move |e, _spec, visible, floating| {
        visible.then_some((*e, 30 + if floating { margin as u32 } else { 0 }))
    });
    host.mount_panel(Box::new(bar_driver), Some(dp1.clone()))
        .expect("mount bleed bar");
    host.mount_panel(
        Box::new(
            RunePanelComponent::new(
                SurfaceSpec {
                    panel_id: TOOLTIP_SURFACE_ID.to_owned(),
                    role: PanelRole::Hud,
                    layer: SurfaceLayer::Overlay,
                    placement: crate::surface::SurfacePlacement::Rect(LogicalRect {
                        x: 0.0,
                        y: 0.0,
                        width: 120.0,
                        height: 28.0,
                    }),
                    exclusive_zone: None,
                    keyboard_mode: KeyboardMode::None,
                    initially_visible: false,
                    glass_blur_px: 0,
                    glass_opacity_u8: u8::MAX,
                },
                (),
                |_: &(), _cx: &mut rune::Cx<()>| rune::el().w_full().h_full(),
            )
            .expect("create tooltip panel"),
        ),
        None,
    )
    .expect("mount tooltip panel");
}
