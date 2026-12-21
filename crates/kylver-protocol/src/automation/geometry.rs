// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transform {
    #[default]
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "90")]
    Rotate90,
    #[serde(rename = "180")]
    Rotate180,
    #[serde(rename = "270")]
    Rotate270,
    #[serde(rename = "flipped")]
    Flipped,
    #[serde(rename = "flipped-90")]
    Flipped90,
    #[serde(rename = "flipped-180")]
    Flipped180,
    #[serde(rename = "flipped-270")]
    Flipped270,
}

impl Transform {
    fn inverse(self, [x, y]: [f64; 2], [w, h]: [u32; 2]) -> [f64; 2] {
        let (w, h) = (f64::from(w), f64::from(h));
        match self {
            Self::Normal => [x, y],
            Self::Rotate90 => [h - y, x],
            Self::Rotate180 => [w - x, h - y],
            Self::Rotate270 => [y, w - x],
            Self::Flipped => [w - x, y],
            Self::Flipped90 => [y, x],
            Self::Flipped180 => [x, h - y],
            Self::Flipped270 => [h - y, w - x],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoordinateMapper {
    origin_logical: [f64; 2],
    scale_120: u32,
    transform: Transform,
    // Both image sizes are in displayed orientation. Preview rounding can differ per axis.
    native_size_px: [u32; 2],
    size_px: [u32; 2],
}

impl CoordinateMapper {
    pub fn new(
        origin_logical: [f64; 2],
        scale_120: u32,
        transform: Transform,
        native_size_px: [u32; 2],
        size_px: [u32; 2],
    ) -> Option<Self> {
        if scale_120 == 0 || !origin_logical.into_iter().all(f64::is_finite) {
            return None;
        }
        if size_px
            .into_iter()
            .zip(native_size_px)
            .any(|(preview, native)| preview == 0 || preview > native)
        {
            return None;
        }
        Some(Self {
            origin_logical,
            scale_120,
            transform,
            native_size_px,
            size_px,
        })
    }

    pub fn pixel_center_logical(&self, pixel: [u32; 2]) -> Option<[f64; 2]> {
        if pixel
            .into_iter()
            .zip(self.size_px)
            .any(|(p, extent)| p >= extent)
        {
            return None;
        }
        let native = std::array::from_fn(|i| {
            (f64::from(pixel[i]) + 0.5) * f64::from(self.native_size_px[i])
                / f64::from(self.size_px[i])
        });
        let point = self.transform.inverse(native, self.native_size_px);
        Some(std::array::from_fn(|i| {
            self.origin_logical[i] + point[i] * 120.0 / f64::from(self.scale_120)
        }))
    }

    pub fn native_region(&self, [x, y, w, h]: [u32; 4]) -> Option<[u32; 4]> {
        let [left, width] = self.native_span(0, x, w)?;
        let [top, height] = self.native_span(1, y, h)?;
        Some([left, top, width, height])
    }

    fn native_span(&self, axis: usize, start: u32, len: u32) -> Option<[u32; 2]> {
        let end = start.checked_add(len)?;
        if len == 0 || end > self.size_px[axis] {
            return None;
        }
        let native = u64::from(self.native_size_px[axis]);
        let preview = u64::from(self.size_px[axis]);
        let first = u64::from(start) * native / preview;
        let last = (u64::from(end) * native).div_ceil(preview);
        Some([first as u32, (last - first) as u32])
    }
}

pub fn window_point_logical(
    origin: [f64; 2],
    relative: [f64; 2],
    geometry_offset: [f64; 2],
) -> Option<[f64; 2]> {
    let point = std::array::from_fn(|i| origin[i] + relative[i] - geometry_offset[i]);
    point.into_iter().all(f64::is_finite).then_some(point)
}
