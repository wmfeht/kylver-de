// SPDX-License-Identifier: MIT

pub mod adaptive;
pub mod annotate;
pub mod auth;
pub mod post_action;
pub mod tags;

use kylver_protocol::automation::{ErrorCode, geometry::Transform};

pub type Rect = [u32; 4];

const BYTES_PER_PIXEL: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaFrame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl RgbaFrame {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, ErrorCode> {
        let expected = pixel_byte_len([width, height])?;
        if pixels.len() != expected {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    pub fn from_pixel(width: u32, height: u32, rgba: [u8; 4]) -> Result<Self, ErrorCode> {
        let total_bytes = pixel_byte_len([width, height])?;
        let pixel_count = total_bytes / BYTES_PER_PIXEL;
        let mut pixels = Vec::with_capacity(total_bytes);
        for _ in 0..pixel_count {
            pixels.extend_from_slice(&rgba);
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    pub const fn size_px(&self) -> [u32; 2] {
        [self.width, self.height]
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn get_pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let offset = self.pixel_offset([x, y]);
        [
            self.pixels[offset],
            self.pixels[offset + 1],
            self.pixels[offset + 2],
            self.pixels[offset + 3],
        ]
    }

    pub fn put_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let offset = self.pixel_offset([x, y]);
        self.pixels[offset..offset + BYTES_PER_PIXEL].copy_from_slice(&rgba);
    }

    pub fn blit(&mut self, src: &Self, dst: [u32; 2]) {
        let copy_w = src.width.min(self.width.saturating_sub(dst[0])) as usize;
        let copy_h = src.height.min(self.height.saturating_sub(dst[1])) as usize;
        let row_bytes = copy_w * BYTES_PER_PIXEL;
        for row in 0..copy_h {
            let src_start = row * src.width as usize * BYTES_PER_PIXEL;
            let dst_start =
                ((dst[1] as usize + row) * self.width as usize + dst[0] as usize) * BYTES_PER_PIXEL;
            self.pixels[dst_start..dst_start + row_bytes]
                .copy_from_slice(&src.pixels[src_start..src_start + row_bytes]);
        }
    }

    pub fn encode_png(&self) -> Result<Vec<u8>, ErrorCode> {
        let mut output = Vec::new();
        let mut encoder = png::Encoder::new(&mut output, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|_| ErrorCode::Internal)?;
        writer
            .write_image_data(&self.pixels)
            .map_err(|_| ErrorCode::Internal)?;
        writer.finish().map_err(|_| ErrorCode::Internal)?;
        Ok(output)
    }

    fn pixel_offset(&self, [x, y]: [u32; 2]) -> usize {
        ((y as usize) * (self.width as usize) + (x as usize)) * BYTES_PER_PIXEL
    }
}

fn pixel_byte_len([width, height]: [u32; 2]) -> Result<usize, ErrorCode> {
    if width == 0 || height == 0 {
        return Err(ErrorCode::InvalidArgument);
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|count| count.checked_mul(BYTES_PER_PIXEL))
        .ok_or(ErrorCode::InvalidArgument)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameIdentity {
    pub wl_surface_id: u32,
    pub generation: u64,
    pub frame_seq: u64,
    pub structural_revision: u64,
    pub semantic_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceGeometry {
    pub origin_logical: [f64; 2],
    pub size_logical: [u32; 2],
    pub scale_120: u32,
    pub transform: u8,
}

impl SurfaceGeometry {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.scale_120 == 0 || self.transform > 3 {
            return Err(ErrorCode::InvalidArgument);
        }
        if !self.origin_is_finite() {
            return Err(ErrorCode::InvalidArgument);
        }
        let _ = self.unrotated_pixel_size()?;
        Ok(())
    }

    fn origin_is_finite(&self) -> bool {
        self.origin_logical.into_iter().all(f64::is_finite)
    }

    pub fn matches_exact(&self, other: &Self) -> bool {
        self.origin_logical[0].to_bits() == other.origin_logical[0].to_bits()
            && self.origin_logical[1].to_bits() == other.origin_logical[1].to_bits()
            && self.size_logical == other.size_logical
            && self.scale_120 == other.scale_120
            && self.transform == other.transform
    }

    pub fn protocol_transform(&self) -> Result<Transform, ErrorCode> {
        match self.transform {
            0 => Ok(Transform::Normal),
            1 => Ok(Transform::Rotate90),
            2 => Ok(Transform::Rotate180),
            3 => Ok(Transform::Rotate270),
            _ => Err(ErrorCode::InvalidArgument),
        }
    }

    pub fn unrotated_pixel_size(&self) -> Result<[u32; 2], ErrorCode> {
        let w = scale_dim(self.size_logical[0], self.scale_120)?;
        let h = scale_dim(self.size_logical[1], self.scale_120)?;
        Ok([w, h])
    }

    pub fn displayed_pixel_size(&self) -> Result<[u32; 2], ErrorCode> {
        let [w, h] = self.unrotated_pixel_size()?;
        match self.transform {
            0 | 2 => Ok([w, h]),
            1 | 3 => Ok([h, w]),
            _ => Err(ErrorCode::InvalidArgument),
        }
    }

    pub fn project_logical_rect(&self, bounds_logical: [f64; 4]) -> Result<Rect, ErrorCode> {
        self.validate()?;
        if !valid_logical_rect(bounds_logical) {
            return Err(ErrorCode::InvalidArgument);
        }
        let [lx, ly, lw, lh] = bounds_logical;
        let [sw, sh] = self.unrotated_pixel_size()?;
        let factor = f64::from(self.scale_120) / 120.0;
        let x0 = checked_round(lx * factor)?.clamp(0, sw);
        let y0 = checked_round(ly * factor)?.clamp(0, sh);
        let x1 = checked_round((lx + lw) * factor)?.clamp(0, sw);
        let y1 = checked_round((ly + lh) * factor)?.clamp(0, sh);
        if x1 <= x0 || y1 <= y0 {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(rotate_rect(
            [x0, y0, x1 - x0, y1 - y0],
            [sw, sh],
            self.transform,
        ))
    }
}

fn valid_logical_rect(bounds: [f64; 4]) -> bool {
    bounds.into_iter().all(f64::is_finite) && bounds[2] > 0.0 && bounds[3] > 0.0
}

fn scale_dim(logical: u32, scale_120: u32) -> Result<u32, ErrorCode> {
    if logical == 0 || scale_120 == 0 {
        return Err(ErrorCode::InvalidArgument);
    }
    let scaled = u64::from(logical)
        .checked_mul(u64::from(scale_120))
        .and_then(|v| v.checked_add(60))
        .map(|v| v / 120)
        .ok_or(ErrorCode::InvalidArgument)?;
    u32::try_from(scaled)
        .ok()
        .filter(|&v| v > 0)
        .ok_or(ErrorCode::InvalidArgument)
}

fn checked_round(value: f64) -> Result<u32, ErrorCode> {
    if !value.is_finite() {
        return Err(ErrorCode::InvalidArgument);
    }
    let rounded = value.round();
    if rounded <= 0.0 {
        return Ok(0);
    }
    if rounded > f64::from(u32::MAX) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(rounded as u32)
}

// Forward rotation matching kylver_protocol::automation::geometry::Transform::inverse.
fn rotate_rect([x, y, w, h]: Rect, [sw, sh]: [u32; 2], transform: u8) -> Rect {
    match transform {
        1 => [y, sw.saturating_sub(x + w), h, w],
        2 => [sw.saturating_sub(x + w), sh.saturating_sub(y + h), w, h],
        3 => [sh.saturating_sub(y + h), x, h, w],
        _ => [x, y, w, h],
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProtectionState {
    pub protected: bool,
    pub locked: bool,
    pub modal_replaced: bool,
}

impl ProtectionState {
    pub const fn is_blocked(self) -> bool {
        self.protected || self.locked || self.modal_replaced
    }

    pub fn check(self) -> Result<(), ErrorCode> {
        if self.is_blocked() {
            return Err(ErrorCode::Blocked);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapshotState {
    pub identity: FrameIdentity,
    pub geometry: SurfaceGeometry,
    pub protection: ProtectionState,
}

impl SnapshotState {
    pub fn matches(&self, other: &Self) -> bool {
        self.identity == other.identity && self.geometry.matches_exact(&other.geometry)
    }
}
