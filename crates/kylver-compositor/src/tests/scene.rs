// SPDX-License-Identifier: MIT

use kylver_core::Size;

#[test]
fn software_cursor_sprite_has_opaque_outline_and_white_fill() {
    use crate::backend::scene::{
        CURSOR_HEIGHT, CURSOR_WIDTH, default_cursor_rgba, rasterize_cursor_rgba,
    };
    let default_rgba = default_cursor_rgba();
    let rgba = rasterize_cursor_rgba(&[
        "X...............",
        "XX..............",
        "X.X.............",
        "X..X............",
        "X...X...........",
        "X....X..........",
        "X.....X.........",
        "X......X........",
        "X.......X.......",
        "X........X......",
        "X.........X.....",
        "X..........X....",
        "X......XXXXX....",
        "X...X..X........",
        "X..X.X..X.......",
        "X.X..X..X.......",
        "XX....X..X......",
        "X.....X..X......",
        ".......X..X.....",
        ".......X..X.....",
        "........XX......",
        "................",
    ]);
    assert_eq!(default_rgba, rgba);
    assert_eq!(rgba.len(), (CURSOR_WIDTH * CURSOR_HEIGHT * 4) as usize);
    // Hotspot (0, 0) is dark opaque outline.
    assert_eq!(&rgba[0..4], &[11, 14, 20, 255]);
    // Interior pixel at (1, 2) is bright opaque fill.
    let idx = (2 * (CURSOR_WIDTH as usize) + 1) * 4;
    assert_eq!(&rgba[idx..idx + 4], &[244, 247, 252, 255]);
}

#[test]
fn pad_strips_cover_only_exposed_growing_edges_and_skip_shrinking() {
    use smithay::utils::{Physical, Rectangle};

    use crate::backend::scene::compute_pad_strips;

    let clip = Rectangle::<i32, Physical>::new((100, 40).into(), (600, 400).into());

    // Shrinking (committed larger than animated clip): zero pad strips, pure 1:1 crop.
    assert_eq!(
        compute_pad_strips(clip, Size::new(800, 500), 1.0),
        [None, None]
    );

    // Growing in both axes: right strip covers full height; bottom strip covers committed width.
    let [right, bottom] = compute_pad_strips(clip, Size::new(500, 320), 1.0);
    assert_eq!(
        right,
        Some(Rectangle::<i32, Physical>::new(
            (600, 40).into(),
            (100, 400).into()
        ))
    );
    assert_eq!(
        bottom,
        Some(Rectangle::<i32, Physical>::new(
            (100, 360).into(),
            (500, 80).into()
        ))
    );

    // Before first client commit: full animated rect padded seamlessly.
    assert_eq!(
        compute_pad_strips(clip, Size::new(0, 0), 1.0),
        [Some(clip), None]
    );
}

#[test]
fn resize_crossfade_eases_out_monotonically_to_zero() {
    use std::time::Duration;

    use crate::backend::scene::crossfade_old_alpha;

    let dur = Duration::from_millis(120);
    assert!((crossfade_old_alpha(Duration::ZERO, dur) - 1.0).abs() < 1e-6);
    let mid = crossfade_old_alpha(Duration::from_millis(60), dur);
    assert!((mid - 0.25).abs() < 1e-5);
    assert_eq!(crossfade_old_alpha(dur, dur), 0.0);
    assert_eq!(crossfade_old_alpha(Duration::from_millis(200), dur), 0.0);
}
