// SPDX-License-Identifier: MIT

//! Built-in fallback cursor outlines. Each X marks a dark edge pixel.

use super::CursorSprite;

pub(super) const POINTER: &[&str] = &[
    ".....XX.........",
    "....X..X........",
    "....X..X........",
    "....X..X........",
    "....X..XXX......",
    "....X..X..XXX...",
    "..XXX..X..X..XX.",
    ".X..X..X..X..X.X",
    ".X..X........X.X",
    "..X.X..........X",
    "..X............X",
    "...X...........X",
    "...X..........X.",
    "....X.........X.",
    "....X........X..",
    ".....X.......X..",
    ".....XXXXXXXX...",
    "................",
];

pub(super) const TEXT: &[&str] = &[
    "...XXXX.XXXX....",
    "...X...X...X....",
    "....XXX.XXX.....",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "....XXX.XXX.....",
    "...X...X...X....",
    "...XXXX.XXXX....",
];

pub(super) const MOVE: &[&str] = &[
    ".......XX.......",
    "......X..X......",
    ".....X....X.....",
    "....XXX..XXX....",
    "......X..X......",
    "..XX..X..X..XX..",
    ".X..XXX..XXX..X.",
    "X..............X",
    "X..............X",
    ".X..XXX..XXX..X.",
    "..XX..X..X..XX..",
    "......X..X......",
    "....XXX..XXX....",
    ".....X....X.....",
    "......X..X......",
    ".......XX.......",
];

pub(super) const HORIZONTAL_RESIZE: &[&str] = &[
    "................",
    "................",
    "................",
    "................",
    "....XX....XX....",
    "...X.X....X.X...",
    "..X..XXXXXX..X..",
    ".X............X.",
    "X..............X",
    ".X............X.",
    "..X..XXXXXX..X..",
    "...X.X....X.X...",
    "....XX....XX....",
    "................",
    "................",
    "................",
];

pub(super) const VERTICAL_RESIZE: &[&str] = &[
    ".......XX.......",
    "......X..X......",
    ".....X....X.....",
    "....X......X....",
    "...XXX....XXX...",
    ".....X....X.....",
    ".....X....X.....",
    ".....X....X.....",
    ".....X....X.....",
    ".....X....X.....",
    ".....X....X.....",
    "...XXX....XXX...",
    "....X......X....",
    ".....X....X.....",
    "......X..X......",
    ".......XX.......",
];

pub(super) const CROSSHAIR: &[&str] = &[
    "......XXX.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "XXXXXXX.XXXXXXX.",
    "X.............X.",
    "XXXXXXX.XXXXXXX.",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......X.X.......",
    "......XXX.......",
    "................",
];

pub(super) fn rasterize_ascii_sprite(
    pattern: &[&str],
    hotspot_x: i32,
    hotspot_y: i32,
) -> CursorSprite {
    let h = pattern.len();
    let w = pattern.first().map_or(1, |row| row.len());
    let mut straight = vec![0_u8; w * h * 4];
    for (y, row) in pattern.iter().enumerate() {
        rasterize_row(row.as_bytes(), &mut straight[y * w * 4..]);
    }
    CursorSprite::from_straight_rgba8(
        (
            u32::try_from(w).unwrap_or(16),
            u32::try_from(h).unwrap_or(16),
        ),
        (hotspot_x, hotspot_y),
        &straight,
    )
}

fn rasterize_row(row: &[u8], pixels: &mut [u8]) {
    let Some(last_wall) = row.iter().rposition(|&ch| ch == b'X') else {
        return;
    };
    // Fill only between pairs of walls. Anything after the final wall stays transparent.
    let mut inside = false;
    for (x, &ch) in row[..=last_wall].iter().enumerate() {
        let color = if ch == b'X' {
            inside = !inside;
            [11, 14, 20, 255]
        } else if inside {
            [244, 247, 252, 255]
        } else {
            continue;
        };
        pixels[x * 4..x * 4 + 4].copy_from_slice(&color);
    }
}
