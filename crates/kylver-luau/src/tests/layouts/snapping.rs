// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::{LayoutValue, OutputId, ResizeEdges, WindowSizeHints};

fn desktop(layouts: &mut Layouts) -> Desktop<'_> {
    let mut desk = layouts.desktop(DEFAULT_FLOATING_LAYOUT_ID, Size::new(1600, 1000));
    desk.apply(Action::SetTopInset(30));
    desk.apply(Action::SetWindowGaps {
        inner_gap: 10,
        outer_gap: 12,
    });
    desk
}

fn move_to(desk: &mut Desktop<'_>, window: WindowId, pointer: (f32, f32)) {
    let r = desk.rect(window);
    desk.apply(Action::BeginMove {
        window,
        pointer: (r.x + 80.0, r.y + 16.0),
    });
    desk.apply(Action::UpdateGrab { pointer });
}

fn drop_at(desk: &mut Desktop<'_>, window: WindowId, pointer: (f32, f32)) {
    move_to(desk, window, pointer);
    desk.apply(Action::EndGrab);
}

fn drag_edge(desk: &mut Desktop<'_>, window: WindowId, edges: ResizeEdges, delta: (f32, f32)) {
    let r = desk.rect(window);
    let x = if edges.left { r.x } else { r.x + r.width };
    let y = if edges.top { r.y } else { r.y + r.height };
    desk.apply(Action::BeginResize {
        window,
        pointer: (x, y),
        edges: Some(edges),
    });
    desk.apply(Action::UpdateGrab {
        pointer: (x + delta.0, y + delta.1),
    });
}

#[test]
fn preview_only_commits_on_release_and_dragging_away_restores_size() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = desktop(&mut layouts);
    let [id] = desk.add_windows();
    let original = desk.rect(id);
    let top = Rect::new(12.0, 42.0, 1576.0, 468.0);
    move_to(&mut desk, id, (800.0, 31.0));
    assert_eq!(desk.state.drop_preview(), Some(top));
    desk.apply(Action::CancelGrab);
    assert_eq!(desk.state.drop_preview(), None);
    assert_eq!(desk.rect(id), original);

    drop_at(&mut desk, id, (800.0, 31.0));
    assert_eq!(desk.rect(id), top);
    drop_at(&mut desk, id, (800.0, 999.0));
    assert_eq!(desk.rect(id), Rect::new(12.0, 520.0, 1576.0, 468.0));
    drop_at(&mut desk, id, (600.0, 200.0));
    let restored = desk.rect(id);
    assert_eq!(
        (restored.width, restored.height),
        (original.width, original.height)
    );
}

#[test]
fn pinned_and_regular_halves_resize_live_and_roll_back_together() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = desktop(&mut layouts);
    let ids @ [left, right] = desk.add_windows();
    desk.apply(Action::ToggleFloating { id: right });
    drop_at(&mut desk, left, (0.0, 500.0));
    drop_at(&mut desk, right, (1599.0, 500.0));
    let before = ids.map(|id| desk.rect(id));
    assert_eq!(
        before,
        [
            Rect::new(12.0, 42.0, 783.0, 946.0),
            Rect::new(805.0, 42.0, 783.0, 946.0)
        ]
    );

    drag_edge(&mut desk, right, ResizeEdges::LEFT, (100.0, 0.0));
    assert_eq!(desk.rect(left).width, 883.0);
    assert_eq!(desk.rect(right).x, 905.0);
    desk.apply(Action::CancelGrab);
    assert_eq!(ids.map(|id| desk.rect(id)), before);
    assert_eq!(
        ids.map(|id| desk.window(id).floating_rect),
        before.map(Some)
    );
}

#[test]
fn late_client_size_updates_cannot_break_a_snapped_divider() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = desktop(&mut layouts);
    let [left, right] = desk.add_windows();
    drop_at(&mut desk, left, (1.0, 500.0));
    drop_at(&mut desk, right, (1599.0, 500.0));
    let rounded = Rect::new(12.0, 42.0, 780.0, 941.0);
    desk.apply(Action::UpdateFloatingRect {
        id: left,
        rect: rounded,
    });
    assert_eq!(desk.rect(left), Rect::new(12.0, 42.0, 783.0, 946.0));
    drag_edge(&mut desk, right, ResizeEdges::LEFT, (100.0, 0.0));
    desk.apply(Action::UpdateFloatingRect {
        id: left,
        rect: rounded,
    });
    desk.apply(Action::EndGrab);
    assert_eq!(desk.rect(left), Rect::new(12.0, 42.0, 883.0, 946.0));
    assert_eq!(desk.rect(right).x, 905.0);
}

#[test]
fn shared_corner_keeps_four_quarters_aligned_across_reload() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = desktop(&mut layouts);
    let ids @ [tl, tr, bl, br] = desk.add_windows();
    for (id, point) in
        ids.into_iter()
            .zip([(1.0, 1.0), (1599.0, 1.0), (1.0, 999.0), (1599.0, 999.0)])
    {
        drop_at(&mut desk, id, point);
    }
    drag_edge(&mut desk, br, ResizeEdges::TOP_LEFT, (100.0, 50.0));
    desk.apply(Action::EndGrab);
    desk.registry.rescan_and_reload();
    desk.apply(Action::Relayout);
    desk.assert_rects(
        [
            (tl, Rect::new(12.0, 42.0, 883.0, 518.0)),
            (tr, Rect::new(905.0, 42.0, 683.0, 518.0)),
            (bl, Rect::new(12.0, 570.0, 883.0, 418.0)),
            (br, Rect::new(905.0, 570.0, 683.0, 418.0)),
        ],
        DEFAULT_FLOATING_LAYOUT_ID,
    );
}

#[test]
fn full_height_divider_respects_both_neighbors_size_limits() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = desktop(&mut layouts);
    let [left, top, bottom] = desk.add_windows();
    drop_at(&mut desk, left, (1.0, 500.0));
    drop_at(&mut desk, top, (1599.0, 1.0));
    drop_at(&mut desk, bottom, (1599.0, 999.0));
    desk.apply(Action::SetWindowSizeHints {
        id: top,
        hints: WindowSizeHints {
            min_width: 650,
            ..WindowSizeHints::UNCONSTRAINED
        },
    });
    desk.apply(Action::SetWindowSizeHints {
        id: bottom,
        hints: WindowSizeHints {
            max_width: 810,
            ..WindowSizeHints::UNCONSTRAINED
        },
    });
    drag_edge(&mut desk, left, ResizeEdges::RIGHT, (400.0, 0.0));
    desk.apply(Action::EndGrab);
    assert_eq!(
        [left, top, bottom].map(|id| desk.rect(id).width),
        [916.0, 650.0, 650.0]
    );
    desk.apply(Action::ResizeFocused {
        dx: -400.0,
        dy: 0.0,
    });
    assert_eq!(
        [left, top, bottom].map(|id| desk.rect(id).width),
        [756.0, 810.0, 810.0]
    );
}

#[test]
fn snap_commands_follow_gap_changes_and_restore_the_original_frame() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = desktop(&mut layouts);
    let [left, right] = desk.add_windows();
    let original = desk.rect(right);
    drop_at(&mut desk, left, (1.0, 500.0));
    desk.apply(Action::FocusWindow { id: right });
    desk.apply(Action::LayoutCommand {
        command: "snap".into(),
        args: [("zone".into(), LayoutValue::String("right".into()))].into(),
    });
    for (inner_gap, outer_gap) in [(17, 23), (0, 0), (10, 12)] {
        desk.apply(Action::SetWindowGaps {
            inner_gap,
            outer_gap,
        });
        let [a, b] = [left, right].map(|id| desk.rect(id));
        assert_eq!(a.x, outer_gap as f32);
        assert_eq!(b.x - a.x - a.width, inner_gap as f32);
        assert_eq!(b.x + b.width, 1600.0 - outer_gap as f32);
    }
    desk.apply(Action::LayoutCommand {
        command: "unsnap".into(),
        args: Default::default(),
    });
    assert_eq!(desk.rect(right), original);
}

#[test]
fn free_move_can_straddle_a_monitor_boundary_without_transferring_ownership() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = layouts.desktop(DEFAULT_FLOATING_LAYOUT_ID, FULL_HD);
    desk.apply(Action::OutputAdded(super::floating::second_output(2)));
    desk.apply(Action::FocusOutput { id: OutputId(1) });
    let [id] = desk.add_windows();
    let r = desk.rect(id);
    desk.apply(Action::BeginMove {
        window: id,
        pointer: (r.x + 300.0, r.y + 20.0),
    });
    desk.apply(Action::UpdateGrab {
        pointer: (1800.0, 200.0),
    });
    assert_eq!(desk.state.drop_preview(), None);
    desk.apply(Action::EndGrab);
    assert_eq!(desk.window(id).output, OutputId(1));
    assert_eq!(desk.rect(id), Rect::new(1500.0, 180.0, r.width, r.height));
}

#[test]
fn moving_a_snapped_window_to_another_output_keeps_the_drop_position() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = layouts.desktop(DEFAULT_FLOATING_LAYOUT_ID, FULL_HD);
    desk.apply(Action::OutputAdded(super::floating::second_output(2)));
    desk.apply(Action::FocusOutput { id: OutputId(1) });
    let [id] = desk.add_windows();
    drop_at(&mut desk, id, (1.0, 500.0));
    let before = desk.rect(id);
    drop_at(&mut desk, id, (2200.0, 25.0));
    assert_eq!(desk.window(id).output, OutputId(2));
    assert_eq!(
        desk.rect(id),
        Rect::new(2120.0, 9.0, before.width, before.height)
    );
    assert_eq!(desk.window(id).floating_rect, Some(desk.rect(id)));
}

#[test]
fn maximize_and_fullscreen_round_trip_preserves_snap_and_restore_bounds() {
    let mut layouts = Layouts::discover(Some(DEFAULT_FLOATING_LAYOUT_ID));
    let mut desk = desktop(&mut layouts);
    let [id] = desk.add_windows();
    let original = desk.rect(id);
    drop_at(&mut desk, id, (1.0, 500.0));
    let snapped = desk.rect(id);
    desk.apply(Action::SetMaximized {
        id,
        maximized: true,
    });
    desk.apply(Action::SetMaximized {
        id,
        maximized: false,
    });
    assert_eq!(desk.rect(id), snapped);
    desk.apply(Action::SetFullscreen {
        id,
        fullscreen: true,
    });
    desk.apply(Action::SetFullscreen {
        id,
        fullscreen: false,
    });
    assert_eq!(desk.rect(id), snapped);
    desk.apply(Action::LayoutCommand {
        command: "unsnap".into(),
        args: Default::default(),
    });
    assert_eq!(desk.rect(id), original);
}
