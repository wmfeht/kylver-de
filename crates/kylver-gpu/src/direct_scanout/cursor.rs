// SPDX-License-Identifier: MIT

/// Hardware capabilities of a KMS cursor plane (`DRM_PLANE_TYPE_CURSOR`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HardwareCursorCaps {
    /// Maximum supported cursor buffer width in pixels (e.g. `64` or `256`).
    pub max_width: u32,
    /// Maximum supported cursor buffer height in pixels (e.g. `64` or `256`).
    pub max_height: u32,
    /// Whether the hardware cursor plane accepts premultiplied `DRM_FORMAT_ARGB8888` buffers.
    pub supports_argb8888: bool,
}

/// Pure description of a pointer cursor candidate evaluated for hardware cursor plane offload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HardwareCursorCandidate {
    /// Cursor sprite width in pixels.
    pub width: u32,
    /// Cursor sprite height in pixels.
    pub height: u32,
    /// Horizontal hotspot offset in cursor-local pixels (`0..width`).
    pub hotspot_x: i32,
    /// Vertical hotspot offset in cursor-local pixels (`0..height`).
    pub hotspot_y: i32,
    /// Pointer X coordinate on the output in pixels.
    pub x: i32,
    /// Pointer Y coordinate on the output in pixels.
    pub y: i32,
    /// Whether the cursor is currently visible.
    pub visible: bool,
    /// Whether the cursor buffer uses premultiplied `DRM_FORMAT_ARGB8888`.
    pub is_argb8888: bool,
}

/// Evaluates whether a pointer cursor candidate can be presented on the KMS hardware cursor plane
/// (`DRM_PLANE_TYPE_CURSOR`) without falling back to software compositing.
///
/// Requires `cursor.visible`, `caps.supports_argb8888 && cursor.is_argb8888`, non-empty dimensions
/// within `1..=caps.max_width` and `1..=caps.max_height`, and a non-negative hotspot strictly
/// inside `(0..cursor.width, 0..cursor.height)`.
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
