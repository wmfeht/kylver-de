// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn review_floating_notch_matches_rendered_chrome_and_widget_origin() {
    let tmp = TempDir::new().expect("tempdir");
    install_right_widget(&tmp, "test.widget", "W");
    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());
    let composer = LuauBarExtensions::new(
        Arc::new(Mutex::new(mgr)),
        Arc::default(),
        ShellDispatcher::noop(),
    );
    for edge in [BarEdge::Bottom, BarEdge::Right] {
        for enabled in [true, false] {
            check_cutout_widget(&composer, edge, enabled);
        }
    }
}

fn check_cutout_widget(composer: &LuauBarExtensions, edge: BarEdge, enabled: bool) {
    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let mut snap = ServiceHub::offline().snapshot();
    snap.config.bar.position = edge;
    snap.config.bar.floating = true;
    snap.config.bar.display_cutouts_enabled = enabled;
    let notch = kylver_shell_core::NotchSpec {
        connector: "DP-1".into(),
        edge,
        width: 200.0,
        height: 50.0,
        notch_floor: None,
    };
    let bar = StatusBar::for_output(&output)
        .with_notch(Some(notch))
        .with_zone_indicators(composer.zone_indicators_hook());
    let size = output.logical_size();
    let mut ctx = SurfaceContext::new("bar:DP-1", Arc::new(snap), Some(output), size, 1.0, true);
    let surface = bar.desired_geometry(&ctx, size, true).expect("bar surface");
    ctx.logical_size = (surface.width, surface.height);
    let mut bar = bar.into_rune_component(ctx).expect("mount bar");
    for dt in [0.0, 1.0 / 60.0] {
        let _ = bar
            .step_frame(dt, &ShellDispatcher::noop())
            .expect("layout bar");
    }
    let elements = bar.cpu_runtime().runtime().elements();
    let rect = |key: &str| {
        elements
            .iter()
            .find(|el| el.key.as_deref() == Some(key))
            .expect("element")
            .rect
    };
    let chrome = rect("status-bar-root");
    let thickness = if enabled {
        50.0
    } else {
        BarMetrics::default().bar_thickness(edge)
    };
    assert_eq!(
        if edge.is_horizontal() {
            chrome[3]
        } else {
            chrome[2]
        },
        thickness
    );
    let local = rect("luau-bar-anchor:test.widget");
    let anchor = composer
        .bar_anchors
        .any_for_owner("test.widget")
        .expect("widget")
        .rect;
    // Rune delivers the previous frame's local bounds before subpixel layout settles.
    assert!((anchor.x - surface.x - local[0]).abs() < 0.1);
    assert!((anchor.y - surface.y - local[1]).abs() < 0.1);
}
