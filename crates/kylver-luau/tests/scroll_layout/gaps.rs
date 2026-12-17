// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn window_gaps_live_relayout_gapless_and_cache_invalidation_across_layouts() {
    check_dwindle_gaps();
    check_master_gaps();
    check_scroll_gaps();
}

fn split_layout(id: &str) -> Layout {
    let mut layout = Layout::load(layouts_dir(), id, Size::new(1600, 900));
    layout.add_windows([1, 2, 3]);
    layout
}

fn remove_gaps(layout: &mut Layout) -> Vec<Effect> {
    layout.apply(Action::SetWindowGaps {
        inner_gap: 0,
        outer_gap: 0,
    })
}

fn assert_first_window_reconfigured(effects: &[Effect]) {
    assert!(
        effects
            .iter()
            .any(|fx| matches!(fx, Effect::ConfigureWindow { id, .. } if *id == WindowId(1)))
    );
}

fn assert_origin(rect: Rect, x: f32, y: f32) {
    assert_eq!(rect.x, x);
    assert_eq!(rect.y, y);
}

fn assert_gapless_split(left: Rect, right: Rect) {
    assert_origin(left, 0.0, 0.0);
    assert_eq!(left.height, 900.0);
    assert_eq!(right.x, left.width);
}

fn assert_split_origin(left: Rect, right: Rect, inner: f32, outer: f32) {
    assert_origin(left, outer, outer);
    assert_eq!(left.height, 900.0 - 2.0 * outer);
    assert_eq!(right.x, left.x + left.width + inner);
}

fn assert_gapless_stack(top: Rect, bottom: Rect, height: f32) {
    assert_eq!(bottom.y, top.height);
    assert_eq!(top.height + bottom.height, height);
}

fn assert_stack(top: Rect, bottom: Rect, inner: f32, bottom_edge: f32) {
    assert_eq!(bottom.y, top.y + top.height + inner);
    assert_eq!(bottom.y + bottom.height, bottom_edge);
}

fn check_dwindle_gaps() {
    let mut layout = split_layout(DEFAULT_DWINDLE_LAYOUT_ID);
    let fx_zero = remove_gaps(&mut layout);
    assert_first_window_reconfigured(&fx_zero);
    let [r1, r2, r3] = [1, 2, 3].map(|id| layout.rect(id));
    assert_gapless_split(r1, r2);
    assert_eq!(r2.y, 0.0);
    assert_eq!(r1.width + r2.width, 1600.0);
    assert_eq!(r3.x, r2.x);
    assert_gapless_stack(r2, r3, 900.0);

    // Custom gaps (inner=20, outer=32) must invalidate cached Luau ctx and recompute.
    layout.apply(Action::SetWindowGaps {
        inner_gap: 20,
        outer_gap: 32,
    });
    let [r1c, r2c, r3c] = [1, 2, 3].map(|id| layout.rect(id));
    assert_split_origin(r1c, r2c, 20.0, 32.0);
    assert_eq!(r2c.x + r2c.width, 1600.0 - 32.0);
    assert_stack(r2c, r3c, 20.0, 900.0 - 32.0);
}

fn check_master_gaps() {
    let mut layout = split_layout(DEFAULT_MASTER_LAYOUT_ID);
    remove_gaps(&mut layout);
    let [r1, r2, r3] = [1, 2, 3].map(|id| layout.rect(id));
    assert_gapless_split(r1, r2);
    assert_eq!(r1.width + r2.width, 1600.0);
    assert_gapless_stack(r2, r3, 900.0);

    layout.apply(Action::SetWindowGaps {
        inner_gap: 16,
        outer_gap: 24,
    });
    let [r1c, r2c, r3c] = [1, 2, 3].map(|id| layout.rect(id));
    assert_split_origin(r1c, r2c, 16.0, 24.0);
    assert_stack(r2c, r3c, 16.0, 900.0 - 24.0);
}

fn check_scroll_gaps() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);
    // Stack window 3 into column 2 (window 2's column).
    layout.command("consume_or_expel_left");

    let fx_zero = remove_gaps(&mut layout);
    assert_first_window_reconfigured(&fx_zero);
    let [r1, r2, r3] = [1, 2, 3].map(|id| layout.rect(id));
    assert_origin(r1, 0.0, 0.0);
    assert_eq!(r1.width, 960.0);
    assert_eq!(r1.height, 1080.0);
    assert_origin(r2, 960.0, 0.0);
    assert_eq!(r2.width, 960.0);
    assert_eq!(r3.x, 960.0);
    assert_gapless_stack(r2, r3, 1080.0);

    // Switch to custom gaps (inner=20, outer=30): viewport_w = 1860, viewport_h = 1020.
    // 0.5 column width = floor((1860 + 20) * 0.5 - 20 + 1e-6) = 920.
    layout.apply(Action::SetWindowGaps {
        inner_gap: 20,
        outer_gap: 30,
    });
    let [r1c, r2c, r3c] = [1, 2, 3].map(|id| layout.rect(id));
    assert_origin(r1c, 30.0, 30.0);
    assert_eq!(r1c.width, 920.0);
    assert_eq!(r1c.height, 1020.0);
    assert_origin(r2c, 30.0 + 920.0 + 20.0, 30.0);
    assert_stack(r2c, r3c, 20.0, 1080.0 - 30.0);
}
