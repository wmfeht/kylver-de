// SPDX-License-Identifier: MIT

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HardwareCursorCaps {
    pub max_width: u32,
    pub max_height: u32,
    pub supports_argb8888: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HardwareCursorCandidate {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub is_argb8888: bool,
}

#[must_use]
pub fn evaluate_hardware_cursor(
    caps: &HardwareCursorCaps,
    cursor: &HardwareCursorCandidate,
) -> bool {
    if !cursor.visible || !cursor_format_supported(caps, cursor) {
        return false;
    }
    if caps.max_width == 0 || caps.max_height == 0 {
        return false;
    }
    if !(1..=caps.max_width).contains(&cursor.width)
        || !(1..=caps.max_height).contains(&cursor.height)
    {
        return false;
    }
    let hotspot_x_valid = u32::try_from(cursor.hotspot_x).is_ok_and(|hx| hx < cursor.width);
    let hotspot_y_valid = u32::try_from(cursor.hotspot_y).is_ok_and(|hy| hy < cursor.height);
    hotspot_x_valid && hotspot_y_valid
}

fn cursor_format_supported(caps: &HardwareCursorCaps, cursor: &HardwareCursorCandidate) -> bool {
    caps.supports_argb8888 && cursor.is_argb8888
}
