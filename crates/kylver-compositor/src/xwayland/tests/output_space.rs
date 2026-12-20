// SPDX-License-Identifier: MIT

use crate::xwayland::{XWaylandOutputSpace, XWaylandOutputSpec, output_space::x11_rects_overlap};
use kylver_core::{OutputId, Rect};
use smithay::utils::{Logical, Rectangle};
#[test]
fn xwayland_output_space_single_4k_fractional_rotated_and_non_integer_divisible() {
    check_landscape();
    check_portrait();
    check_split();
}

fn check_landscape() {
    // 1. Single 4K output at 1.5x (logical 2560x1440): X11 sees exact 3840x2160.
    let space = XWaylandOutputSpace::from_specs(&[XWaylandOutputSpec {
        output_id: OutputId(1),
        logical_rect: Rect::new(0.0, 0.0, 2560.0, 1440.0),
        physical_size: (3840, 2160),
        scale_120: 180,
    }]);
    let entry = space.entry_for_output(OutputId(1)).expect("output 1");
    assert_eq!(
        entry.x11_rect,
        Rectangle::new((0, 0).into(), (3840, 2160).into())
    );
    assert!((entry.scale_x - 1.5).abs() < 1e-9);
    assert!((entry.scale_y - 1.5).abs() < 1e-9);
    assert_eq!(
        space.logical_rect_to_x11(Rect::new(0.0, 0.0, 2560.0, 1440.0), Some(OutputId(1))),
        Rectangle::new((0, 0).into(), (3840, 2160).into()),
    );
    assert_eq!(
        space.x11_rect_to_logical(
            Rectangle::<i32, Logical>::new((0, 0).into(), (3840, 2160).into()),
            Some(OutputId(1)),
        ),
        Rect::new(0.0, 0.0, 2560.0, 1440.0),
    );
}

fn check_portrait() {
    // 2. Rotated 4K portrait (Transform::_90: oriented physical 2160x3840, logical 1440x2560).
    let portrait = XWaylandOutputSpace::from_specs(&[XWaylandOutputSpec {
        output_id: OutputId(1),
        logical_rect: Rect::new(0.0, 0.0, 1440.0, 2560.0),
        physical_size: (2160, 3840),
        scale_120: 180,
    }]);
    let p_entry = portrait
        .entry_for_output(OutputId(1))
        .expect("portrait output");
    assert_eq!(
        p_entry.x11_rect,
        Rectangle::new((0, 0).into(), (2160, 3840).into())
    );
    assert_eq!(
        portrait.logical_rect_to_x11(Rect::new(0.0, 0.0, 1440.0, 2560.0), Some(OutputId(1))),
        Rectangle::new((0, 0).into(), (2160, 3840).into()),
    );
}

fn check_split() {
    // 3. Non-integer-divisible 2560x1440 @ 1.5x (logical 1707x960): fullscreen maps to exact
    //    2560x1440 (not 2561x1440) and split halves tile seamlessly with zero gap/overlap.
    let qhd = XWaylandOutputSpace::from_specs(&[XWaylandOutputSpec {
        output_id: OutputId(1),
        logical_rect: Rect::new(0.0, 0.0, 1707.0, 960.0),
        physical_size: (2560, 1440),
        scale_120: 180,
    }]);
    assert_eq!(
        qhd.logical_rect_to_x11(Rect::new(0.0, 0.0, 1707.0, 960.0), Some(OutputId(1))),
        Rectangle::new((0, 0).into(), (2560, 1440).into()),
    );
    let left = qhd.logical_rect_to_x11(Rect::new(0.0, 0.0, 853.0, 960.0), Some(OutputId(1)));
    let right = qhd.logical_rect_to_x11(Rect::new(853.0, 0.0, 854.0, 960.0), Some(OutputId(1)));
    assert_eq!(left.loc.x, 0);
    assert_eq!(left.loc.x + left.size.w, right.loc.x);
    assert_eq!(right.loc.x + right.size.w, 2560);
}

fn assert_no_overlaps_and_non_negative(space: &XWaylandOutputSpace) {
    let entries = space.entries();
    for (i, a) in entries.iter().enumerate() {
        assert!(
            a.x11_rect.loc.x >= 0 && a.x11_rect.loc.y >= 0,
            "X11 origin must be non-negative: {:?}",
            a.x11_rect
        );
        for b in &entries[(i + 1)..] {
            assert!(
                !x11_rects_overlap(a.x11_rect, b.x11_rect),
                "X11 output rects must never overlap: {:?} vs {:?}",
                a.x11_rect,
                b.x11_rect
            );
        }
    }
}

#[test]
fn xwayland_output_space_mixed_scale_multi_output_non_overlapping_and_roundtrip() {
    check_side_by_side();
    check_reversed();
    check_vertical();
    check_triple();
}

fn output_a(x: f32, y: f32) -> XWaylandOutputSpec {
    XWaylandOutputSpec {
        output_id: OutputId(1),
        logical_rect: Rect::new(x, y, 1600.0, 900.0),
        physical_size: (1600, 900),
        scale_120: 120,
    }
}

fn output_b(x: f32) -> XWaylandOutputSpec {
    XWaylandOutputSpec {
        output_id: OutputId(2),
        logical_rect: Rect::new(x, 0.0, 2560.0, 1440.0),
        physical_size: (3840, 2160),
        scale_120: 180,
    }
}

fn check_side_by_side() {
    // Case 1 (Issue #169 repro): A = 1600x900 @ 1.0x at (0,0), B = 3840x2160 @ 1.5x at (1600,0).
    let space = XWaylandOutputSpace::from_specs(&[output_a(0.0, 0.0), output_b(1600.0)]);
    assert_no_overlaps_and_non_negative(&space);
    assert_eq!(
        space.entry_for_output(OutputId(1)).expect("A").x11_rect,
        Rectangle::new((0, 0).into(), (1600, 900).into())
    );
    assert_eq!(
        space.entry_for_output(OutputId(2)).expect("B").x11_rect,
        Rectangle::new((1600, 0).into(), (3840, 2160).into())
    );
    check_roundtrip(&space);
}

fn check_roundtrip(space: &XWaylandOutputSpace) {
    // Fullscreen & floating configure round-trip on both outputs.
    assert_eq!(
        space.logical_rect_to_x11(Rect::new(0.0, 0.0, 1600.0, 900.0), Some(OutputId(1))),
        Rectangle::new((0, 0).into(), (1600, 900).into()),
    );
    assert_eq!(
        space.logical_rect_to_x11(Rect::new(1600.0, 0.0, 2560.0, 1440.0), Some(OutputId(2))),
        Rectangle::new((1600, 0).into(), (3840, 2160).into()),
    );
    let float_x11 =
        space.logical_rect_to_x11(Rect::new(1700.0, 100.0, 1000.0, 800.0), Some(OutputId(2)));
    assert_eq!(
        float_x11,
        Rectangle::new((1750, 150).into(), (1500, 1200).into())
    );
    assert_eq!(
        space.x11_rect_to_logical(float_x11, Some(OutputId(2))),
        Rect::new(1700.0, 100.0, 1000.0, 800.0),
    );

    // Override-redirect popups on B and A map to exact parent-aligned logical coords.
    let or_on_b = space.x11_rect_to_logical(
        Rectangle::<i32, Logical>::new((2050, 210).into(), (300, 450).into()),
        None,
    );
    assert_eq!(or_on_b, Rect::new(1900.0, 140.0, 200.0, 300.0));
    let or_on_a = space.x11_rect_to_logical(
        Rectangle::<i32, Logical>::new((200, 100).into(), (200, 300).into()),
        None,
    );
    assert_eq!(or_on_a, Rect::new(200.0, 100.0, 200.0, 300.0));
}

fn check_reversed() {
    // Case 2 (Reversed): B (4K @ 1.5x) on left at (0,0), A (1600x900 @ 1.0x) on right at (2560,0).
    // A must be shifted to x=3840 so it does not overlap B [0..3840].
    let reversed = XWaylandOutputSpace::from_specs(&[output_b(0.0), output_a(2560.0, 0.0)]);
    assert_no_overlaps_and_non_negative(&reversed);
    assert_eq!(
        reversed.entry_for_output(OutputId(2)).expect("B").x11_rect,
        Rectangle::new((0, 0).into(), (3840, 2160).into())
    );
    assert_eq!(
        reversed.entry_for_output(OutputId(1)).expect("A").x11_rect,
        Rectangle::new((3840, 0).into(), (1600, 900).into())
    );
    let a_fs_x11 =
        reversed.logical_rect_to_x11(Rect::new(2560.0, 0.0, 1600.0, 900.0), Some(OutputId(1)));
    assert_eq!(
        a_fs_x11,
        Rectangle::new((3840, 0).into(), (1600, 900).into())
    );
    assert_eq!(
        reversed.x11_rect_to_logical(a_fs_x11, Some(OutputId(1))),
        Rect::new(2560.0, 0.0, 1600.0, 900.0),
    );
}

fn check_vertical() {
    // Case 3 (Vertical stack): B on top, A below B.
    let vertical = XWaylandOutputSpace::from_specs(&[output_b(0.0), output_a(0.0, 1440.0)]);
    assert_no_overlaps_and_non_negative(&vertical);
    assert_eq!(
        vertical.entry_for_output(OutputId(2)).expect("B").x11_rect,
        Rectangle::new((0, 0).into(), (3840, 2160).into())
    );
    assert_eq!(
        vertical.entry_for_output(OutputId(1)).expect("A").x11_rect,
        Rectangle::new((0, 2160).into(), (1600, 900).into())
    );
}

fn check_triple() {
    // Case 4 (Negative logical origin + 3 mixed-scale outputs).
    let triple = XWaylandOutputSpace::from_specs(&[
        XWaylandOutputSpec {
            output_id: OutputId(1),
            logical_rect: Rect::new(-1920.0, 0.0, 1920.0, 1080.0),
            physical_size: (1920, 1080),
            scale_120: 120,
        },
        output_b(0.0),
        XWaylandOutputSpec {
            output_id: OutputId(3),
            logical_rect: Rect::new(2560.0, 0.0, 2048.0, 1152.0),
            physical_size: (2560, 1440),
            scale_120: 150,
        },
    ]);
    assert_no_overlaps_and_non_negative(&triple);
    assert_eq!(
        triple.entry_for_output(OutputId(1)).expect("left").x11_rect,
        Rectangle::new((0, 0).into(), (1920, 1080).into())
    );
    assert_eq!(
        triple.entry_for_output(OutputId(2)).expect("mid").x11_rect,
        Rectangle::new((1920, 0).into(), (3840, 2160).into())
    );
    assert_eq!(
        triple
            .entry_for_output(OutputId(3))
            .expect("right")
            .x11_rect,
        Rectangle::new((5760, 0).into(), (2560, 1440).into())
    );
}
