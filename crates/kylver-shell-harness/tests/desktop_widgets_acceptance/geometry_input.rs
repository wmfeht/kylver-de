// SPDX-License-Identifier: MIT

use kylver_core::Rect;
use kylver_core::desktop_widgets::color::{
    DitherMode, Opacity, PixelCoord, PremulRgba, composite_isolated_group, parse_hex_color,
};
use kylver_core::desktop_widgets::mesh::{MeshGrid, MeshPoint};
use kylver_core::desktop_widgets::mesh_solve::RasterOptions;
use kylver_luau::desktop::{HitRect, InteractiveKind};
use kylver_protocol::desktop_widgets::{DesktopCapabilities, FEATURE_RETAINED_PAINTS};
use kylver_shell_core::desktop_widgets::{
    ConfigAnchor, CoordinatorPaths, DesktopPlaneMode, DesktopWidgetCoordinator,
    DesktopWidgetPlacement, DesktopWidgetsConfig, LogicalOutput, PlacementEditorAction,
    WidgetInputContext, compute_widget_hit_rects, to_protocol_input_region,
};

fn build_regular_grid(rows: usize, cols: usize) -> MeshGrid {
    let mut points = Vec::with_capacity(rows * cols);
    for r in 0..rows {
        for c in 0..cols {
            let x = c as f32 / (cols - 1) as f32;
            let y = r as f32 / (rows - 1) as f32;
            let hex = if (r + c) % 2 == 0 {
                "#73f5dcff"
            } else {
                "#9877fdff"
            };
            points.push(MeshPoint {
                x,
                y,
                color: parse_hex_color(hex).expect("hex"),
            });
        }
    }
    MeshGrid::new(rows, cols, points).expect("valid grid")
}

#[test]
fn geometry_mesh_oracles_alpha_and_invalid_mesh_rejection() {
    for dim in [2usize, 3, 8] {
        let grid = build_regular_grid(dim, dim);
        let rgba = grid
            .rasterize_rgba8(RasterOptions {
                width: 32,
                height: 32,
                opacity: 1.0,
                dither: false,
            })
            .expect("rasterize");
        assert_eq!(rgba.len(), 32 * 32 * 4);
        let sample_pos = (16.5_f32) / 32.0;
        let mid = grid
            .sample_at(sample_pos, sample_pos)
            .expect("interior sample");
        let oracle = mid.to_srgba8_dithered(PixelCoord { x: 16, y: 16 }, DitherMode::Off);
        let idx = (16 * 32 + 16) * 4;
        for ch in 0..4 {
            let diff = rgba[idx + ch].abs_diff(oracle[ch]);
            assert!(diff <= 2, "dim {dim} ch {ch} drift {diff}");
        }
    }

    let c1 = parse_hex_color("#ff0000ff")
        .expect("red")
        .to_premul_linear();
    let c2 = parse_hex_color("#0000ffff")
        .expect("blue")
        .to_premul_linear();
    let grouped = composite_isolated_group(PremulRgba::TRANSPARENT, &[c1, c2], Opacity(0.5));
    assert!((grouped.a - 0.5).abs() < 1e-4);

    let peach = parse_hex_color("#ffae9740").expect("peach alpha");
    let effective_alpha = peach.a * 0.35;
    assert!((effective_alpha - 0.088).abs() < 0.002);

    let mut nan_pts = build_regular_grid(2, 2).points().to_vec();
    nan_pts[0].x = f32::NAN;
    assert!(MeshGrid::new(2, 2, nan_pts).is_err());

    let mut folded = build_regular_grid(3, 3).points().to_vec();
    folded[4].x = 0.99;
    folded[4].y = 0.99;
    folded[5].x = 0.1;
    assert!(MeshGrid::new(3, 3, folded).is_err());
}

fn exercise_keyboard_editor_flow(coord: &mut DesktopWidgetCoordinator) {
    coord.update_outputs(vec![LogicalOutput {
        identity: "DP-1".to_owned(),
        connector: "DP-1".to_owned(),
        is_primary: true,
        mirror_source: None,
        usable_rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
        active_workspace: "1".to_owned(),
    }]);
    let _ = coord.dispatch_editor_action(PlacementEditorAction::EnterEditor);
    let _ =
        coord.dispatch_editor_action(PlacementEditorAction::AddWidget(DesktopWidgetPlacement {
            id: "tide-kb".to_owned(),
            plugin: "kylver.tide".to_owned(),
            output: "primary".to_owned(),
            workspace: "all".to_owned(),
            anchor: ConfigAnchor::TopLeft,
            offset: [10.0, 10.0],
            size: [320.0, 320.0],
            z: 10,
            opacity: 1.0,
            interactive: true,
            enabled: true,
            private: false,
            settings: std::collections::BTreeMap::new(),
        }));
    let _ = coord.dispatch_editor_action(PlacementEditorAction::Nudge {
        id: "tide-kb".to_owned(),
        dx: 10,
        dy: 0,
        shift: true,
    });
    let _ = coord.dispatch_editor_action(PlacementEditorAction::Undo);
    let _ = coord.dispatch_editor_action(PlacementEditorAction::Cancel);
}

#[test]
fn input_click_through_keyboard_editor_and_mixed_protocol_versions() {
    let hit = vec![HitRect {
        key: "mode".to_owned(),
        kind: InteractiveKind::Button,
        box_rect: [76.0, 76.0, 168.0, 168.0],
        disabled: false,
        on_activate: None,
        on_change: None,
    }];
    let ctx = WidgetInputContext {
        bounds: Rect::new(0.0, 0.0, 320.0, 320.0),
        scene_size: (320.0, 320.0),
        opacity: 1.0,
        interactive: true,
        visible: true,
        locked: false,
        editing: false,
        fading_out: false,
    };
    assert_eq!(
        to_protocol_input_region(&compute_widget_hit_rects(ctx, &hit)),
        vec![(76, 76, 168, 168)]
    );
    assert!(
        to_protocol_input_region(&compute_widget_hit_rects(
            WidgetInputContext {
                interactive: false,
                ..ctx
            },
            &hit
        ))
        .is_empty()
    );

    let mut coord = DesktopWidgetCoordinator::new(
        false,
        DesktopWidgetsConfig::default(),
        String::new(),
        CoordinatorPaths {
            config_path: None,
            grants_path: None,
            bundled_dir: None,
            user_dir: None,
        },
    );
    assert!(coord.is_zero_cost());
    assert_eq!(
        coord.plane_mode(),
        DesktopPlaneMode::StaticCompat { max_tile_px: 512 }
    );
    coord.negotiate_capabilities(Some(DesktopCapabilities {
        feature_bits: FEATURE_RETAINED_PAINTS,
        max_widgets: 16,
        max_meshes: 8,
        max_tracks: 64,
        max_payload_bytes: 65_536,
    }));
    assert!(matches!(
        coord.plane_mode(),
        DesktopPlaneMode::Accelerated(_)
    ));

    exercise_keyboard_editor_flow(&mut coord);
    assert!(coord.is_zero_cost());
}
