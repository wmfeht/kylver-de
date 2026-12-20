// SPDX-License-Identifier: MIT

//! Size hints must constrain both the frame and every wire configure.
use super::fixture::{Desktop, Toplevel};
use kylver_core::{Action, Rect, ResizeEdges, WindowId};
use kylver_ssd::SsdInsets;

pub(super) fn interactive() {
    let mut desktop = Desktop::with_layout("kylver.floating");

    let _fixed = check_fixed_size(&mut desktop);
    // 2. Min-size window (`set_min_size(500, 400)`, no max): drag bottom-right (-800, -450)
    //    must clamp frame to 500x400 + SSD insets and configure to 500x400.
    let m_window = desktop.app.titled("min-500x400");
    m_window.role.set_min_size(500, 400);
    desktop.commit(&m_window);
    let initial_cfg = desktop
        .app
        .last_configure(&m_window)
        .expect("initial configure for min-500x400");
    desktop.attach(&m_window, (initial_cfg.0.max(500), initial_cfg.1.max(400)));
    let min_id = desktop.find_window_by_title("min-500x400");
    let min_insets = desktop.insets(min_id);
    check_min_size(&mut desktop, &m_window, min_id, min_insets);
    // Add a maximum to the same window, without remapping or resetting its minimum.
    check_both_bounds(&mut desktop, &m_window, min_id, min_insets);
}

fn check_fixed_size(desktop: &mut Desktop) -> Toplevel {
    // 1. Fixed-size window (`min == max == 250x250`): cannot be dragged smaller and receives no
    //    bogus configure below 250x250.
    let f_window = desktop.app.titled("fixed-250");
    f_window.role.set_min_size(250, 250);
    f_window.role.set_max_size(250, 250);
    desktop.map(&f_window, (250, 250));
    let fixed_id = desktop.find_window_by_title("fixed-250");
    let fixed_insets = desktop.insets(fixed_id);
    let expected_fixed_w = 250.0 + fixed_insets.left + fixed_insets.right;
    let expected_fixed_h = 250.0 + fixed_insets.top + fixed_insets.bottom;
    let fixed_before = desktop.frame(fixed_id);
    assert_eq!(fixed_before.width, expected_fixed_w);
    assert_eq!(fixed_before.height, expected_fixed_h);

    desktop.app.clear_configures(&f_window);
    desktop.drag_bottom_right(fixed_id, fixed_before, (-150.0, -120.0));
    let fixed_during = desktop.frame(fixed_id);
    assert_eq!(fixed_during.width, expected_fixed_w);
    assert_eq!(fixed_during.height, expected_fixed_h);
    desktop.state.dispatch(Action::EndGrab);
    desktop.pump();
    for &(cw, ch) in desktop.app.configures(&f_window).unwrap_or(&[]) {
        assert_eq!(
            (cw, ch),
            (250, 250),
            "fixed-size window must never get a configure other than 250x250"
        );
    }

    // Floating keyboard resize must also leave fixed-size window unchanged.
    desktop.state.dispatch(Action::ResizeFocused {
        dx: -64.0,
        dy: -64.0,
    });
    desktop.pump();
    let fixed_after_kb = desktop.frame(fixed_id);
    assert_eq!(fixed_after_kb.width, expected_fixed_w);
    assert_eq!(fixed_after_kb.height, expected_fixed_h);
    f_window
}

fn check_min_size(
    desktop: &mut Desktop,
    m_window: &Toplevel,
    min_id: WindowId,
    min_insets: SsdInsets,
) {
    let min_before = desktop.frame(min_id);
    desktop.app.clear_configures(m_window);
    desktop.drag_bottom_right(min_id, min_before, (-800.0, -450.0));
    let min_during = desktop.frame(min_id);
    assert_eq!(min_during.width, 500.0 + min_insets.left + min_insets.right);
    assert_eq!(
        min_during.height,
        400.0 + min_insets.top + min_insets.bottom
    );
    desktop.state.dispatch(Action::EndGrab);
    desktop.pump();
    let min_after = desktop.frame(min_id);
    assert_eq!(min_after.width, 500.0 + min_insets.left + min_insets.right);
    assert_eq!(min_after.height, 400.0 + min_insets.top + min_insets.bottom);
    let min_cfgs = desktop.app.configures(m_window).expect("min configures");
    assert!(!min_cfgs.is_empty());
    for &(cw, ch) in min_cfgs {
        assert!(
            cw >= 500 && ch >= 400,
            "configure {cw}x{ch} went below min_size 500x400"
        );
    }
    assert_eq!(*min_cfgs.last().expect("last"), (500, 400));
}

fn check_both_bounds(
    desktop: &mut Desktop,
    m_window: &Toplevel,
    min_id: WindowId,
    min_insets: SsdInsets,
) {
    // 3. Bounded window (`min 500x400`, `max 700x550`) dragged from top-left: must clamp both
    //    min and max AND keep the anchored bottom-right edge fixed (no window slide/drift).
    m_window.role.set_max_size(700, 550);
    desktop.commit(m_window);
    desktop.state.dispatch(Action::SetFloatingRect {
        id: min_id,
        rect: Rect::new(
            200.0,
            150.0,
            600.0 + min_insets.left + min_insets.right,
            480.0 + min_insets.top + min_insets.bottom,
        ),
    });
    desktop.pump();
    let tl_start = desktop.frame(min_id);
    let anchor = (tl_start.x + tl_start.width, tl_start.y + tl_start.height);
    desktop.app.clear_configures(m_window);
    desktop.state.dispatch(Action::BeginResize {
        window: min_id,
        pointer: (tl_start.x, tl_start.y),
        edges: Some(ResizeEdges::TOP_LEFT),
    });
    // Shrink past min via top-left edge.
    desktop.state.dispatch(Action::UpdateGrab {
        pointer: (tl_start.x + 400.0, tl_start.y + 400.0),
    });
    desktop.pump();
    let tl_min = desktop.frame(min_id);
    assert_eq!(tl_min.width, 500.0 + min_insets.left + min_insets.right);
    assert_eq!(tl_min.height, 400.0 + min_insets.top + min_insets.bottom);
    assert_bottom_right(tl_min, anchor);

    // Grow past max via top-left edge.
    desktop.state.dispatch(Action::UpdateGrab {
        pointer: (tl_start.x - 400.0, tl_start.y - 400.0),
    });
    desktop.pump();
    let tl_max = desktop.frame(min_id);
    assert_eq!(tl_max.width, 700.0 + min_insets.left + min_insets.right);
    assert_eq!(tl_max.height, 550.0 + min_insets.top + min_insets.bottom);
    assert_bottom_right(tl_max, anchor);
    desktop.state.dispatch(Action::EndGrab);
    desktop.pump();
    for &(cw, ch) in desktop
        .app
        .configures(m_window)
        .expect("bounded configures")
    {
        assert!(
            (500..=700).contains(&cw) && (400..=550).contains(&ch),
            "bounded configure {cw}x{ch} outside [500..=700] x [400..=550]"
        );
    }
}

fn assert_bottom_right(rect: Rect, (anchor_r, anchor_b): (f32, f32)) {
    assert!((rect.x + rect.width - anchor_r).abs() < 0.01);
    assert!((rect.y + rect.height - anchor_b).abs() < 0.01);
}

pub(super) fn keyboard(layout_id: &str) {
    let mut desktop = Desktop::with_layout(layout_id);

    let w1_window = desktop.app.titled("tiled-w1");
    desktop.map(&w1_window, (700, 800));

    let w2_window = desktop.app.titled("tiled-w2");
    w2_window.role.set_min_size(700, 600);
    desktop.map(&w2_window, (700, 800));

    let w2_id = desktop.find_window_by_title("tiled-w2");
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(w2_id),
        "{layout_id}: W2 must be focused"
    );
    desktop.app.clear_configures(&w2_window);
    let steps = [
        (-64.0, 0.0, 10usize),
        (64.0, 0.0, 10usize),
        (0.0, -64.0, 5usize),
        (0.0, 64.0, 5usize),
    ];
    for (dx, dy, count) in steps {
        for step in 0..count {
            desktop.state.dispatch(Action::ResizeFocused { dx, dy });
            desktop.pump();
            let context = format!("{layout_id} step ({dx},{dy})#{step}");
            assert_tiled_minimum(&desktop, w2_id, &w2_window, &context);
        }
    }

    // Verify ALL recorded configures for W2 respected 700x600.
    for &(cw, ch) in desktop.app.configures(&w2_window).unwrap_or(&[]) {
        assert!(
            cw >= 700 && ch >= 600,
            "{layout_id}: recorded configure {cw}x{ch} violated min_size 700x600"
        );
    }
}

fn assert_tiled_minimum(desktop: &Desktop, w2_id: WindowId, w2_window: &Toplevel, context: &str) {
    let insets = desktop.insets(w2_id);
    let pose = desktop
        .state
        .core
        .window(w2_id)
        .expect("w2")
        .desired_pose
        .rect;
    let min_outer_w = 700.0 + insets.left + insets.right;
    let min_outer_h = 600.0 + insets.top + insets.bottom;
    assert!(
        pose.width >= min_outer_w - 0.5,
        "{context}: W2 pose width {} dropped below min outer {min_outer_w}",
        pose.width
    );
    assert!(
        pose.height >= min_outer_h - 0.5,
        "{context}: W2 pose height {} dropped below min outer {min_outer_h}",
        pose.height
    );
    if let Some((cw, ch)) = desktop.app.last_configure(w2_window) {
        assert!(
            cw >= 700,
            "{context}: W2 configure width {cw} dropped below min_size 700"
        );
        assert!(
            ch >= 600,
            "{context}: W2 configure height {ch} dropped below min_size 600"
        );
    }
}
