// SPDX-License-Identifier: MIT

use super::*;

const OUTER: f32 = 12.0;
const INNER: f32 = 10.0;

#[test]
fn gap_aware_proportion_math_and_always_center_single_column() {
    // 1920x1080, outer = 12, inner = 10 => viewport_w = 1896.
    let mut layout = Layout::scroll();

    // Lone window stays at 50% (943px) and centered (NOT stretched to 100%).
    layout.add(1);
    let p1 = layout.rect(1);
    assert_eq!(p1.width, 943.0);
    let viewport_center = 12.0 + 1896.0 * 0.5;
    let win_center = p1.x + p1.width * 0.5;
    assert!(
        (win_center - viewport_center).abs() <= 1.0,
        "single column must be centered: win_center={win_center}, viewport_center={viewport_center}"
    );

    // Two 0.5 columns + 1 inner gap == viewport_w (1896) exact.
    layout.add(2);
    assert_eq!(layout.rect(1).width + 10.0 + layout.rect(2).width, 1896.0);
    assert_eq!(layout.rect(1).x, 12.0);
    assert_eq!(layout.rect(2).x, 12.0 + 943.0 + 10.0);

    // Three 1/3 columns on viewport_w = 1898 (output 1922, outer 12, inner 10):
    // floor((1898 + 10) * (1/3) - 10 + 1e-6) = 626; 626 * 3 + 20 = 1898 exact!
    let mut thirds = Layout::scroll_at(Size::new(1922, 1080));
    for id in 1..=3 {
        thirds.add(id);
        thirds.set_width("0.3333333333");
    }
    let total = thirds.rect(1).width + thirds.rect(2).width + thirds.rect(3).width + 20.0;
    assert_eq!(total, 1898.0);
}

#[test]
fn per_side_struts_constrain_viewport_origin_and_dimensions() {
    let plugin = ScrollOverride::new();
    plugin
        .write_defaults(
            r#"default_column_width = "0.5"
always_center_single_column = false
strut_left = 40
strut_right = 60
strut_top = 20
strut_bottom = 30"#,
        )
        .expect("write manifest with struts");

    let mut layout = plugin.load();
    layout.apply(Action::SetTopInset(36));

    // outer = 12, inner = 10, top_inset = 36, struts L=40, R=60, T=20, B=30.
    // viewport_x0 = 40 + 12 = 52
    // viewport_y0 = 36 + 20 + 12 = 68
    // viewport_w  = 1920 - 40 - 60 - 24 = 1796 => 0.5 col_w = floor((1796 + 10) * 0.5 - 10 + 1e-6) = 893
    // viewport_h  = 1080 - 36 - 20 - 30 - 24 = 970
    layout.add(1);
    let r = layout.rect(1);
    assert_eq!(r, Rect::new(52.0, 68.0, 893.0, 970.0));
}

#[test]
fn odd_viewport_two_half_columns_stay_visible_without_camera_shift() {
    let mut layout = Layout::scroll_at(Size::new(1517, 853));
    let mut next_ws = 1_u32;
    let mut next_id = 1_u64;

    for case in [
        (Size::new(1517, 853), 741.0),
        (Size::new(1707, 960), 836.0),
        (Size::new(1536, 864), 751.0),
        (Size::new(1600, 900), 783.0),
    ] {
        layout.apply(Action::OutputResized(case.0));

        for mode in ["on-overflow", "never"] {
            let ws = next_ws;
            next_ws += 1;
            layout.apply(Action::SwitchWorkspace(ws));

            layout.set_center_mode(mode);

            let id1 = next_id;
            let id2 = next_id + 1;
            next_id += 2;
            check_half_columns(&mut layout, case, mode, [id1, id2]);
        }
    }

    // Verify the `"auto"` width fallback (uncommitted client -> 0.5 proportion) at 1517x853.
    layout.apply(Action::OutputResized(Size::new(1517, 853)));
    layout.apply(Action::SwitchWorkspace(next_ws));
    layout.set_center_mode("on-overflow");
    let auto1 = next_id;
    let auto2 = next_id + 1;
    for id in [auto1, auto2] {
        layout.add(id);
        layout.set_width("auto");
    }
    let r1 = layout.rect(auto1);
    let r2 = layout.rect(auto2);
    assert_eq!(r1.width, 741.0);
    assert_eq!(r2.width, 741.0);
    assert!(r1.x >= OUTER && r2.x + r2.width <= 1517.0 - OUTER);

    check_odd_strut();
}

#[test]
fn proportional_thirds_and_full_width_never_overflow_across_viewport_widths() {
    let mut layout = Layout::scroll_at(Size::new(1517, 900));
    let mut next_ws = 1_u32;
    let mut next_id = 1_u64;

    // Cover all three mod-3 remainders of (vp_w + inner) around odd/fractional-scale widths.
    for out_w in [1517, 1518, 1519, 1707, 1708, 1709, 1920, 1921, 1922] {
        layout.apply(Action::OutputResized(Size::new(out_w, 900)));

        for spec in ["0.3333333333", "0.33333"] {
            let ws = next_ws;
            next_ws += 1;
            layout.apply(Action::SwitchWorkspace(ws));

            layout.set_center_mode("on-overflow");

            let ids = [next_id, next_id + 1, next_id + 2];
            next_id += 3;
            check_thirds(&mut layout, ids, out_w, spec);
        }
    }

    check_full_widths(&mut layout, next_ws, next_id);
}

fn check_full_widths(layout: &mut Layout, mut next_ws: u32, mut next_id: u64) {
    // Continue on the same strip with fresh workspaces for each full-width spec.
    for out_w in [1517, 1707, 1920] {
        layout.apply(Action::OutputResized(Size::new(out_w, 900)));
        let vp_w = out_w as f32 - OUTER * 2.0;
        for spec in ["1.0", "100%"] {
            let ws = next_ws;
            next_ws += 1;
            layout.apply(Action::SwitchWorkspace(ws));
            let id = next_id;
            next_id += 1;
            layout.add(id);
            layout.set_width(spec);
            let r = layout.rect(id);
            assert_eq!(
                r.width, vp_w,
                "out_w={out_w} spec={spec}: 1.0 column must fill full viewport width"
            );
            assert_eq!(r.x, OUTER);
        }
    }
}

fn check_half_columns(
    layout: &mut Layout,
    (size, expected_col_w): (Size, f32),
    mode: &str,
    [id1, id2]: [u64; 2],
) {
    let Size {
        width: out_w,
        height: out_h,
    } = size;
    layout.add_windows([id1, id2]);
    let r1_f2 = layout.rect(id1);
    let r2_f2 = layout.rect(id2);
    let vp_w = out_w as f32 - OUTER * 2.0;
    assert_eq!(
        r1_f2.width, expected_col_w,
        "{out_w}x{out_h} ({mode}): col 1 width"
    );
    assert_eq!(
        r2_f2.width, expected_col_w,
        "{out_w}x{out_h} ({mode}): col 2 width"
    );
    assert!(
        r1_f2.width + INNER + r2_f2.width <= vp_w,
        "{out_w}x{out_h} ({mode}): two 0.5 columns must not overflow viewport {vp_w}"
    );
    let vp_left = OUTER;
    let vp_right = vp_left + vp_w;
    assert!(
        r1_f2.x >= vp_left && r1_f2.x + r1_f2.width <= vp_right,
        "{out_w}x{out_h} ({mode}, focus=2): col 1 must be fully visible: {r1_f2:?} in [{vp_left}, {vp_right}]"
    );
    assert!(
        r2_f2.x >= vp_left && r2_f2.x + r2_f2.width <= vp_right,
        "{out_w}x{out_h} ({mode}, focus=2): col 2 must be fully visible: {r2_f2:?} in [{vp_left}, {vp_right}]"
    );
    assert!(layout.pose(id1).hover_focusable);
    assert!(layout.pose(id2).hover_focusable);

    // Switching focus back to column 1 must keep both columns visible with zero camera shift.
    layout.focus(id1);
    let r1_f1 = layout.rect(id1);
    let r2_f1 = layout.rect(id2);
    assert_eq!(
        r1_f1, r1_f2,
        "{out_w}x{out_h} ({mode}): focusing col 1 must not shift camera"
    );
    assert_eq!(
        r2_f1, r2_f2,
        "{out_w}x{out_h} ({mode}): focusing col 1 must not shift col 2"
    );

    // Switching focus back to column 2 must also keep camera completely stationary.
    layout.focus(id2);
    assert_eq!(layout.rect(id1), r1_f2);
    assert_eq!(layout.rect(id2), r2_f2);
}

fn check_odd_strut() {
    // Verify odd working-area width caused by an odd strut on an even output (1920 -> vp.w = 1895).
    let plugin = ScrollOverride::new();
    plugin
        .write_defaults(
            r#"default_column_width = "0.5"
center_focused_column = "on-overflow"
strut_left = 1"#,
        )
        .expect("write manifest with odd strut");
    let mut strut = plugin.load();
    strut.add_windows([1, 2]);
    // vp.x0 = 13, vp.w = 1920 - 1 - 24 = 1895 => floor((1895 + 10) * 0.5 - 10 + 1e-6) = 942.
    let sr1 = strut.rect(1);
    let sr2 = strut.rect(2);
    assert_eq!(sr1.width, 942.0);
    assert_eq!(sr2.width, 942.0);
    assert!(sr1.x >= 13.0 && sr2.x + sr2.width <= 13.0 + 1895.0);
    strut.focus(1);
    assert_eq!(strut.rect(1), sr1);
    assert_eq!(strut.rect(2), sr2);
}

fn check_thirds(layout: &mut Layout, ids: [u64; 3], out_w: i32, spec: &str) {
    for id in ids {
        layout.add(id);
        layout.set_width(spec);
    }
    let vp_left = OUTER;
    let vp_w = out_w as f32 - OUTER * 2.0;
    let vp_right = vp_left + vp_w;
    let total = layout.rect(ids[0]).width
        + layout.rect(ids[1]).width
        + layout.rect(ids[2]).width
        + INNER * 2.0;
    assert!(
        total <= vp_w,
        "out_w={out_w} spec={spec}: three 1/3 columns overflowed viewport ({total} > {vp_w})"
    );
    if spec == "0.3333333333" && ((out_w - 24 + 10) % 3 == 0) {
        assert_eq!(
            total, vp_w,
            "out_w={out_w}: exact 1/3 columns should fill divisible viewport width"
        );
    }

    let snap = ids.map(|id| layout.rect(id));
    for r in snap {
        assert!(
            r.x >= vp_left && r.x + r.width <= vp_right,
            "out_w={out_w} spec={spec}: column must fit in [{vp_left}, {vp_right}]: {r:?}"
        );
    }

    // Cycling focus across all three columns must not shift camera.
    for id in [ids[0], ids[1], ids[2], ids[0]] {
        layout.focus(id);
        assert_eq!(
            ids.map(|id| layout.rect(id)),
            snap,
            "out_w={out_w} spec={spec}: focusing col {id} must not shift camera"
        );
    }
}
