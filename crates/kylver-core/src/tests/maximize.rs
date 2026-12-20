// SPDX-License-Identifier: MIT

use super::*;

fn assert_maximized_tile(state: &CompositorState, id: WindowId, rect: Rect) {
    let win = state.window(id).expect("tile");
    assert!(win.maximized && win.configured_maximized);
    assert!(!win.floating);
    let pose = &win.desired_pose;
    assert_eq!(pose.rect, rect);
    assert!((MAXIMIZED_TILED_Z..FLOATING_BASE_Z).contains(&pose.z_index));
}

fn assert_tile_configure(effects: &[Effect], id: WindowId, size: Size, maximized: bool) {
    assert!(
        effects.contains(&Effect::ConfigureWindow {
            id,
            size,
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized,
            suspended: false
        }),
        "{effects:?}"
    );
}

#[test]
fn tiled_maximize_and_toggle_maximize_cover_usable_area_without_disturbing_order() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(32));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    let w2_tiled_before = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!(state.window_order(), &[w1, w2]);

    let max_fx = reduce(&mut state, Action::ToggleMaximize);
    assert_maximized_tile(&state, w2, Rect::new(0.0, 32.0, 1920.0, 1048.0));
    assert_tile_configure(&max_fx, w2, Size::new(1920, 1048), true);
    // Unmaximizing returns w2 to its exact tiled layout slot and order.
    let unmax_fx = reduce(&mut state, Action::ToggleMaximize);
    let w2_restored = state.window(w2).expect("w2");
    assert!(!w2_restored.maximized && !w2_restored.configured_maximized);
    assert_eq!(w2_restored.desired_pose.rect, w2_tiled_before);
    assert_eq!(state.window_order(), &[w1, w2]);
    let size = Size::new(
        w2_tiled_before.width.round() as i32,
        w2_tiled_before.height.round() as i32,
    );
    assert_tile_configure(&unmax_fx, w2, size, false);
}

#[test]
fn floating_maximize_saves_and_restores_pre_maximize_floating_rect() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let _ = reduce(&mut state, Action::SetTopInset(36));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let original = Rect::new(200.0, 140.0, 720.0, 480.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: original,
        },
    );
    assert_eq!(state.window(w1).expect("w1").floating_rect, Some(original));

    let max_fx = maximize_window(&mut state, w1);
    let win = state.window(w1).expect("w1");
    assert!(win.floating && win.maximized);
    assert_eq!(win.pre_maximize_floating_rect, Some(original));
    let pose = &win.desired_pose;
    assert_eq!(pose.rect, Rect::new(0.0, 36.0, 1600.0, 864.0));
    assert!(pose.z_index >= FLOATING_BASE_Z);
    assert!(max_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(1600, 864),
        activated: true,
        tiled: false,
        fullscreen: false,
        maximized: true,
        suspended: false,
    }));

    // Redundant SetMaximized(true) must not clobber pre_maximize_floating_rect.
    let _ = maximize_window(&mut state, w1);
    assert_eq!(
        state.window(w1).expect("w1").pre_maximize_floating_rect,
        Some(original)
    );

    let unmax_fx = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: false,
        },
    );
    let restored = state.window(w1).expect("w1");
    assert!(!restored.maximized);
    assert_eq!(restored.pre_maximize_floating_rect, None);
    assert_eq!(
        (restored.floating_rect, restored.desired_pose.rect),
        (Some(original), original)
    );
    let expected = Effect::ConfigureWindow {
        id: w1,
        size: Size::new(720, 480),
        activated: true,
        tiled: false,
        fullscreen: false,
        maximized: false,
        suspended: false,
    };
    assert!(unmax_fx.contains(&expected));
}

#[test]
fn fullscreen_takes_precedence_over_maximized_and_restores_cleanly() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(40));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let _ = maximize_window(&mut state, w1);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect,
        Rect::new(0.0, 40.0, 1920.0, 1040.0)
    );

    // Fullscreen covers full output including top inset and takes visual precedence.
    let fs_fx = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    let win_fs = state.window(w1).expect("w1");
    assert!(win_fs.fullscreen && win_fs.maximized);
    assert!(!win_fs.configured_maximized);
    let pose = &win_fs.desired_pose;
    assert_eq!(pose.rect, Rect::new(0.0, 0.0, 1920.0, 1080.0));
    assert_eq!(pose.z_index, FULLSCREEN_Z);
    assert!(fs_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(1920, 1080),
        activated: true,
        tiled: false,
        fullscreen: true,
        maximized: false,
        suspended: false,
    }));

    // Leaving fullscreen restores maximized usable area cleanly.
    let unfs_fx = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: false,
        },
    );
    let win_back = state.window(w1).expect("w1");
    assert!(!win_back.fullscreen);
    assert_maximized_tile(&state, w1, Rect::new(0.0, 40.0, 1920.0, 1040.0));
    assert_tile_configure(&unfs_fx, w1, Size::new(1920, 1040), true);
    // Re-enter fullscreen then call SetMaximized(true) -> clears fullscreen!
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    assert!(state.window(w1).expect("w1").fullscreen);
    let _ = maximize_window(&mut state, w1);
    let cleared = state.window(w1).expect("w1");
    assert!(!cleared.fullscreen);
    assert!(cleared.maximized);
    assert_eq!(
        cleared.desired_pose.rect,
        Rect::new(0.0, 40.0, 1920.0, 1040.0)
    );
}

#[test]
fn toggle_maximize_exits_fullscreen_into_maximized_when_maximized_was_preserved() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(32));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let _ = maximize_window(&mut state, w1);
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    let win_fs = state.window(w1).expect("w1");
    assert!(win_fs.fullscreen);
    assert!(win_fs.maximized);
    assert!(!win_fs.configured_maximized);

    // ToggleMaximize from fullscreen (even when maximized was preserved) must exit fullscreen
    // into effective maximized state rather than staying fullscreen.
    let fx = reduce(&mut state, Action::ToggleMaximize);
    let win = state.window(w1).expect("w1");
    assert!(!win.fullscreen);
    assert_maximized_tile(&state, w1, Rect::new(0.0, 32.0, 1920.0, 1048.0));
    assert_tile_configure(&fx, w1, Size::new(1920, 1048), true);
}

#[test]
fn focused_maximized_tiled_window_always_tops_many_unfocused_maximized_tiled_windows() {
    let (mut state, ids) = desktop::<30>(Size::new(1920, 1080));
    for &id in &ids {
        let _ = maximize_window(&mut state, id);
    }

    let focused_id = ids[0];
    let _ = reduce(&mut state, Action::FocusWindow { id: focused_id });
    let focused_z = state
        .window(focused_id)
        .expect("focused")
        .desired_pose
        .z_index;
    assert_eq!(focused_z, FLOATING_BASE_Z - 1);

    for &other_id in &ids[1..] {
        let z = state.window(other_id).expect("other").desired_pose.z_index;
        assert!(
            z < focused_z,
            "unfocused maximized tiled window z={z} must be strictly below focused z={focused_z}"
        );
        assert!(z <= FLOATING_BASE_Z - 2);
    }
}

fn assert_top_maximized(state: &CompositorState, top: WindowId, peer: WindowId) {
    let front = state.window(top).expect("top");
    let behind = state.window(peer).expect("peer");
    assert!(front.maximized && behind.maximized);
    assert_eq!(state.focused_window(), Some(top));
    let z = front.desired_pose.z_index;
    assert_eq!(z, FLOATING_BASE_Z - 1);
    assert!(z > behind.desired_pose.z_index);
    assert_eq!(
        state.windows_back_to_front().last().map(|w| w.id),
        Some(top)
    );
}

#[test]
fn two_maximized_windows_stacking_order_follows_focus_and_unmaximize_clears_peer() {
    let (mut state, [w1, w2]) = desktop(Size::new(1280, 720));
    let _ = maximize_window(&mut state, w1);
    let _ = maximize_window(&mut state, w2);
    assert_top_maximized(&state, w2, w1);
    // FocusWindow(w1) raises w1 strictly above w2 while keeping both maximized.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    assert_top_maximized(&state, w1, w2);
    // FocusNext cycles to w2 and raises w2 strictly above w1.
    let _ = reduce(&mut state, Action::FocusNext);
    assert_top_maximized(&state, w2, w1);
    // FocusDirection(Left) uses underlying tiled rects to navigate back to w1 and raise it.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_top_maximized(&state, w1, w2);
    // Workspace switch round-trip preserves w1 focused and on top.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.focused_window(), Some(w1));
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w1));

    // ToggleMaximize on focused w1 must also clear w2's maximize so w1 is not hidden behind w2.
    let _ = reduce(&mut state, Action::ToggleMaximize);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(!state.window(w1).expect("w1").maximized);
    assert!(
        !state.window(w2).expect("w2").maximized,
        "exiting maximize on focused w1 must not leave w2 maximized hiding w1"
    );
}
