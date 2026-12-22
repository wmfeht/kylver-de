// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn single_window_tiles_full_usable_area() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let id = state.allocate_window_id();

    let effects = reduce(&mut state, Action::WindowAdded { id });

    assert_eq!(state.focused_window(), Some(id));
    assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(id) }));
    assert!(effects.contains(&Effect::ConfigureWindow {
        id,
        size: Size::new(976, 576),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn two_windows_split_master_stack_and_reexpand_on_close() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();

    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let effects = reduce(&mut state, Action::WindowAdded { id: w2 });

    // usable_w = 976, inner = 10 -> avail_w = 966. At default 0.55: master = 531, stack = 435.
    assert_eq!(state.focused_window(), Some(w2));
    assert!(effects.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(531, 576),
        activated: false,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
    assert!(effects.contains(&Effect::ConfigureWindow {
        id: w2,
        size: Size::new(435, 576),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));

    let close_effects = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert_eq!(state.focused_window(), Some(w1));
    assert!(close_effects.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(976, 576),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn window_pose_hit_test_inverts_scale_around_anchor() {
    let pose = WindowPose {
        rect: Rect::new(100.0, 100.0, 200.0, 100.0),
        scale: 0.5,
        anchor: Anchor { x: 0.5, y: 0.5 },
        ..WindowPose::default()
    };
    assert_eq!(pose.hit_test_local(200.0, 150.0), Some((100.0, 50.0)));
    assert_eq!(pose.hit_test_local(150.0, 125.0), Some((0.0, 0.0)));
    assert_eq!(pose.hit_test_local(149.0, 150.0), None);
}

#[test]
fn set_floating_rect_floats_and_positions_window() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let dialog = Rect::new(340.0, 180.0, 600.0, 360.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: dialog,
        },
    );
    let win = state.window(w1).expect("window exists");
    assert!(win.floating);
    assert_eq!(win.floating_rect, Some(dialog));
    assert_eq!(win.desired_pose.rect, dialog);
}

#[test]
fn hidden_window_pose_blocks_hit_testing() {
    let mut pose = WindowPose {
        rect: Rect::new(0.0, 0.0, 400.0, 300.0),
        hidden: false,
        hover_focusable: false,
        ..WindowPose::default()
    };
    assert_eq!(pose.hit_test_local(100.0, 100.0), Some((100.0, 100.0)));
    assert!(!pose.hover_focusable);

    pose.hidden = true;
    assert_eq!(pose.hit_test_local(100.0, 100.0), None);
}

#[test]
fn swap_master_skips_plugin_ordered_and_floating_layouts_but_works_on_master_and_dwindle() {
    // 1. Plugin-ordered layout: SwapMaster leaves state.order untouched and emits no ConfigureWindow.
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = MockStatefulLayout::default();
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    for id in [w1, w2, w3] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut engine));
    }
    engine.custom_overview_order = Some(vec![w2, w3, w1]);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w3 },
        Some(&mut engine),
    );
    let fx = reduce_with_layout(&mut state, Action::SwapMaster, Some(&mut engine));
    assert_eq!(state.active_workspace_window_order(), vec![w1, w2, w3]);
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "SwapMaster no-op on plugin-ordered layout must not trigger relayout"
    );

    // 2. Floating layout: SwapMaster leaves state.order untouched.
    let mut float_state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut float_state,
        Action::SetAvailableLayouts {
            layouts: vec![FLOATING_LAYOUT_ID.to_owned()],
            default_layout: FLOATING_LAYOUT_ID.to_owned(),
        },
    );
    let f1 = float_state.allocate_window_id();
    let f2 = float_state.allocate_window_id();
    let _ = reduce(&mut float_state, Action::WindowAdded { id: f1 });
    let _ = reduce(&mut float_state, Action::WindowAdded { id: f2 });
    let _ = reduce(&mut float_state, Action::SwapMaster);
    assert_eq!(float_state.active_workspace_window_order(), vec![f1, f2]);

    // 3. Master and dwindle layouts: SwapMaster swaps focused tiled window with primary slot.
    for layout_id in [DEFAULT_LAYOUT_ID, DWINDLE_LAYOUT_ID] {
        let mut tiled_state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(
            &mut tiled_state,
            Action::SetAvailableLayouts {
                layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), DWINDLE_LAYOUT_ID.to_owned()],
                default_layout: layout_id.to_owned(),
            },
        );
        let a = tiled_state.allocate_window_id();
        let b = tiled_state.allocate_window_id();
        let c = tiled_state.allocate_window_id();
        for id in [a, b, c] {
            let _ = reduce(&mut tiled_state, Action::WindowAdded { id });
        }
        // Focused is `c`; SwapMaster swaps `c` with `a`.
        let _ = reduce(&mut tiled_state, Action::SwapMaster);
        assert_eq!(
            tiled_state.active_workspace_window_order(),
            vec![c, b, a],
            "{layout_id}: SwapMaster from stack window must swap with primary slot"
        );
        // Focused is still `c` (now at tiled[0]); SwapMaster swaps tiled[0] with tiled[1].
        let _ = reduce(&mut tiled_state, Action::SwapMaster);
        assert_eq!(
            tiled_state.active_workspace_window_order(),
            vec![b, c, a],
            "{layout_id}: SwapMaster from primary slot must swap with first stack window"
        );
    }
}

fn assert_gaps(state: &CompositorState, windows: [WindowId; 2], inner: f32, outer: f32) {
    let [master, stack] = windows.map(|id| state.window(id).expect("tile").desired_pose.rect);
    assert_eq!(
        (master.x, master.y, master.height),
        (outer, outer, 800.0 - 2.0 * outer)
    );
    assert_eq!(stack.x, master.x + master.width + inner);
    assert_eq!(stack.x + stack.width, 1000.0 - outer);
}

fn clamped_tiles() -> (CompositorState, [WindowId; 2], Vec<Effect>) {
    let mut state = CompositorState::new(Size::new(1000, 800));
    assert_eq!(state.inner_gap(), DEFAULT_INNER_GAP);
    assert_eq!(state.outer_gap(), DEFAULT_OUTER_GAP);

    let windows = add_windows(&mut state);
    assert_gaps(&state, windows, 10.0, 12.0);
    // Out-of-bounds clamping: -5 -> 0, 100 -> 64.
    let fx_clamped = reduce(
        &mut state,
        Action::SetWindowGaps {
            inner_gap: -5,
            outer_gap: 100,
        },
    );
    assert_eq!(state.inner_gap(), 0);
    assert_eq!(state.outer_gap(), MAX_WINDOW_GAP);
    (state, windows, fx_clamped)
}

fn assert_tiles_configured(effects: &[Effect], windows: [WindowId; 2]) {
    for window in windows {
        assert!(
            effects
                .iter()
                .any(|fx| matches!(fx, Effect::ConfigureWindow { id, .. } if *id == window)),
            "missing configure for {window:?}: {effects:?}"
        );
    }
}

#[test]
fn gap_updates_clamp_to_limits_and_reconfigure_both_tiles() {
    let (state, windows, effects) = clamped_tiles();
    assert_tiles_configured(&effects, windows);
    assert_gaps(&state, windows, 0.0, 64.0);
}

#[test]
fn gapless_tiles_fill_viewport_and_repeating_update_does_not_configure() {
    let (mut state, windows @ [_, w2], _) = clamped_tiles();
    // Only the outer gap changes; both tiles must still be reconfigured.
    let fx_zero = reduce(
        &mut state,
        Action::SetWindowGaps {
            inner_gap: 0,
            outer_gap: 0,
        },
    );
    assert_eq!(state.inner_gap(), 0);
    assert_eq!(state.outer_gap(), 0);
    assert_tiles_configured(&fx_zero, windows);
    assert_gaps(&state, windows, 0.0, 0.0);
    let r2_zero = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!((r2_zero.y, r2_zero.height), (0.0, 800.0));
    // Idempotent update emits no spurious ConfigureWindow.
    let fx_noop = reduce(
        &mut state,
        Action::SetWindowGaps {
            inner_gap: 0,
            outer_gap: 0,
        },
    );
    assert_no_configure(&fx_noop);
    let [w3] = add_windows(&mut state);
    let r2_stack = state.window(w2).expect("w2").desired_pose.rect;
    let r3_stack = state.window(w3).expect("w3").desired_pose.rect;
    assert_eq!(r2_stack.y, 0.0);
    assert_eq!(r3_stack.y, r2_stack.height);
    assert_eq!(r2_stack.height + r3_stack.height, 800.0);
}

#[test]
fn maximum_gaps_on_tiny_output_preserve_positive_dimensions() {
    // Tiny output with maximum 64 px gaps never underflows or produces zero dimensions.
    let mut tiny = CompositorState::new(Size::new(60, 60));
    let _ = reduce(&mut tiny, Action::WindowAdded { id: WindowId(10) });
    let _ = reduce(&mut tiny, Action::WindowAdded { id: WindowId(11) });
    let _ = reduce(
        &mut tiny,
        Action::SetWindowGaps {
            inner_gap: 64,
            outer_gap: 64,
        },
    );
    for id in [WindowId(10), WindowId(11)] {
        let rect = tiny.window(id).expect("tiny win").desired_pose.rect;
        assert!(rect.width >= 1.0 && rect.height >= 1.0);
    }
}

#[test]
fn window_pose_3d_perspective_and_non_uniform_scale_round_trip() {
    let pose = WindowPose {
        rect: Rect::new(200.0, 120.0, 400.0, 300.0),
        scale: 0.9,
        scale_x: 1.25,
        scale_y: 0.75,
        anchor: Anchor { x: 0.25, y: 0.6 },
        rotation: 0.18,
        rotate_x: -0.28,
        rotate_y: 0.42,
        perspective: 800.0,
        ..WindowPose::default()
    };
    assert_eq!(pose.effective_scale(), (0.9 * 1.25, 0.9 * 0.75));
    assert!(pose.has_non_uniform_or_3d_transform());
    assert!(!pose.is_identity_transform());

    let aabb = pose.projected_aabb().expect("valid tilted aabb");
    assert!(aabb.width > 0.0 && aabb.height > 0.0);

    for (lx, ly) in [(0.0, 0.0), (100.0, 180.0), (399.0, 299.0), (200.0, 40.0)] {
        let (sx, sy) = pose.project_point(lx, ly).expect("projected interior");
        assert!(sx >= aabb.x - 1e-3 && sx <= aabb.x + aabb.width + 1e-3);
        assert!(sy >= aabb.y - 1e-3 && sy <= aabb.y + aabb.height + 1e-3);
        let (rlx, rly) = pose.unproject_point(sx, sy).expect("unprojected point");
        assert!((rlx - lx).abs() < 1e-3, "lx expected {lx}, got {rlx}");
        assert!((rly - ly).abs() < 1e-3, "ly expected {ly}, got {rly}");
        if lx >= 1.0 && ly >= 1.0 {
            let (hlx, hly) = pose.hit_test_local(sx, sy).expect("hit test interior");
            assert!((hlx - lx).abs() < 1e-3 && (hly - ly).abs() < 1e-3);
        }
    }

    let (ox, oy) = pose.project_point(-10.0, 50.0).expect("projected outside");
    assert_eq!(pose.hit_test_local(ox, oy), None);
}

#[test]
fn window_pose_rejects_edge_on_and_near_plane_crossings() {
    let edge_on = WindowPose {
        rect: Rect::new(100.0, 100.0, 400.0, 300.0),
        rotate_y: std::f32::consts::FRAC_PI_2,
        perspective: 800.0,
        ..WindowPose::default()
    };
    assert_eq!(edge_on.project_point(200.0, 150.0), None);
    assert_eq!(edge_on.unproject_point(300.0, 250.0), None);
    assert_eq!(edge_on.projected_aabb(), None);
    assert_eq!(edge_on.hit_test_local(300.0, 250.0), None);

    let near_plane = WindowPose {
        rect: Rect::new(100.0, 100.0, 600.0, 300.0),
        rotate_y: 1.1,
        perspective: 200.0,
        ..WindowPose::default()
    };
    assert_eq!(near_plane.projected_corners(), None);
    assert_eq!(near_plane.projected_aabb(), None);
    assert_eq!(near_plane.projection_basis_rows(), None);
    // Anchor center (300, 150) projects to (400, 250) with w = 1.0, yet the window must not
    // intercept hits while another corner crosses behind the near plane.
    assert_eq!(near_plane.hit_test_local(400.0, 250.0), None);
}

#[test]
fn window_pose_treats_non_finite_3d_and_scale_fields_as_non_identity() {
    for nan_pose in [
        WindowPose {
            scale_x: f32::NAN,
            ..WindowPose::default()
        },
        WindowPose {
            scale_y: f32::NAN,
            ..WindowPose::default()
        },
        WindowPose {
            rotate_x: f32::NAN,
            ..WindowPose::default()
        },
        WindowPose {
            rotate_y: f32::INFINITY,
            ..WindowPose::default()
        },
        WindowPose {
            perspective: f32::NAN,
            ..WindowPose::default()
        },
    ] {
        assert!(nan_pose.has_non_uniform_or_3d_transform());
        assert!(!nan_pose.is_identity_transform());
    }
}
