// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

/// Logical rectangle `[x, y, width, height]` in output-local Wayland points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogicalRect {
    /// Horizontal offset from the output's left edge in logical points.
    pub x: f32,
    /// Vertical offset from the output's top edge in logical points.
    pub y: f32,
    /// Width in logical points.
    pub width: f32,
    /// Height in logical points.
    pub height: f32,
}

impl LogicalRect {
    /// Constructs a [`LogicalRect`] from an `El::on_layout` `[x, y, w, h]` array.
    #[must_use]
    pub const fn from_array(rect: [f32; 4]) -> Self {
        Self {
            x: rect[0],
            y: rect[1],
            width: rect[2],
            height: rect[3],
        }
    }

    /// Converts this rectangle to `[x, y, width, height]`.
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    /// Returns `true` if point `(px, py)` lies inside this rectangle (inclusive of start edges).
    #[must_use]
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }

    /// Converts this rectangle to integer `(x, y, width, height)` suitable for
    /// `kylver_shell_panel_v1.set_geometry`.
    #[must_use]
    pub fn to_protocol_geometry(self) -> (i32, i32, u32, u32) {
        let x = if self.x.is_finite() {
            self.x.round() as i32
        } else {
            0
        };
        let y = if self.y.is_finite() {
            self.y.round() as i32
        } else {
            0
        };
        let w = if self.width.is_finite() && self.width >= 1.0 {
            self.width.round() as u32
        } else {
            1
        };
        let h = if self.height.is_finite() && self.height >= 1.0 {
            self.height.round() as u32
        } else {
            1
        };
        (x, y, w, h)
    }

    pub(super) fn has_finite_area(self) -> bool {
        self.to_array().into_iter().all(f32::is_finite) && self.width > 0.0 && self.height > 0.0
    }

    /// Converts this rectangle into an integer `(x, y, width, height)` box suitable for
    /// `wl_region.add`, rounding outward (`floor` on origin, `ceil` on far edges) so fractional
    /// layout coordinates never clip interactive borders. Returns `None` for non-finite or empty
    /// rectangles.
    #[must_use]
    pub fn to_protocol_input_rect(self) -> Option<(i32, i32, i32, i32)> {
        if !self.has_finite_area() {
            return None;
        }
        let x0 = self.x.floor() as i32;
        let y0 = self.y.floor() as i32;
        let x1 = (self.x + self.width).ceil() as i32;
        let y1 = (self.y + self.height).ceil() as i32;
        let width = x1.saturating_sub(x0);
        let height = y1.saturating_sub(y0);
        if width > 0 && height > 0 {
            Some((x0, y0, width, height))
        } else {
            None
        }
    }
}
