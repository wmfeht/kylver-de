// SPDX-License-Identifier: MIT

use crate::dmabuf_pool::compute_frame_geometry;
use image::{ImageFormat, RgbaImage, imageops};
use std::io::Cursor;

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

impl CapturedImage {
    pub fn new(width: u32, height: u32, rgba8: Vec<u8>) -> Result<Self, CaptureError> {
        let geom = compute_frame_geometry(width, height, PixelFormat::Abgr8888)?;
        if rgba8.len() != geom.byte_size {
            return Err(CaptureError::InvalidImageBuffer {
                expected: geom.byte_size,
                actual: rgba8.len(),
            });
        }
        Ok(Self {
            width,
            height,
            rgba8,
        })
    }

    pub fn to_rgba_image(&self) -> Result<RgbaImage, CaptureError> {
        RgbaImage::from_raw(self.width, self.height, self.rgba8.clone()).ok_or_else(|| {
            CaptureError::InvalidImageBuffer {
                expected: (self.width as usize)
                    .saturating_mul(self.height as usize)
                    .saturating_mul(4),
                actual: self.rgba8.len(),
            }
        })
    }

    pub fn downscale_thumbnail(
        &self,
        max_width: u32,
        max_height: u32,
    ) -> Result<Self, CaptureError> {
        let (target_w, target_h) =
            compute_aspect_fit_dimensions(self.width, self.height, max_width, max_height)?;
        if target_w == self.width && target_h == self.height {
            return Ok(self.clone());
        }
        let rgba_img = self.to_rgba_image()?;
        let resized = imageops::resize(
            &rgba_img,
            target_w,
            target_h,
            imageops::FilterType::Triangle,
        );
        Ok(Self {
            width: target_w,
            height: target_h,
            rgba8: resized.into_raw(),
        })
    }

    pub fn to_picker_thumbnail(&self) -> Result<Self, CaptureError> {
        self.downscale_thumbnail(THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
    }

    pub fn encode_png(&self) -> Result<Vec<u8>, CaptureError> {
        let img = self.to_rgba_image()?;
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png)
            .map_err(|err| CaptureError::ImageEncode(err.to_string()))?;
        Ok(out.into_inner())
    }
}

pub fn compute_aspect_fit_dimensions(
    src_width: u32,
    src_height: u32,
    max_width: u32,
    max_height: u32,
) -> Result<(u32, u32), CaptureError> {
    if [src_width, src_height, max_width, max_height].contains(&0) {
        return Err(CaptureError::InvalidDimensions {
            width: src_width,
            height: src_height,
        });
    }
    if src_width <= max_width && src_height <= max_height {
        return Ok((src_width, src_height));
    }

    let w_scaled = u64::from(src_width).saturating_mul(u64::from(max_height));
    let h_scaled = u64::from(src_height).saturating_mul(u64::from(max_width));

    let (target_w, target_h) = if h_scaled <= w_scaled {
        // Width-limited: set width = max_width, scale height proportionally.
        let numerator = u64::from(src_height)
            .saturating_mul(u64::from(max_width))
            .saturating_add(u64::from(src_width) / 2);
        let h = (numerator / u64::from(src_width)).max(1);
        (
            max_width,
            u32::try_from(h).unwrap_or(max_height).min(max_height),
        )
    } else {
        // Height-limited: set height = max_height, scale width proportionally.
        let numerator = u64::from(src_width)
            .saturating_mul(u64::from(max_height))
            .saturating_add(u64::from(src_height) / 2);
        let w = (numerator / u64::from(src_height)).max(1);
        (
            u32::try_from(w).unwrap_or(max_width).min(max_width),
            max_height,
        )
    };

    Ok((target_w.max(1), target_h.max(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thumbnail_downscale_preserves_aspect_ratio_and_encodes_png() {
        // 16:9 full HD -> exact 320x180
        assert_eq!(
            compute_aspect_fit_dimensions(1920, 1080, THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
                .expect("16:9 fit"),
            (320, 180)
        );
        // Portrait 9:16 -> height-limited (101x180)
        assert_eq!(
            compute_aspect_fit_dimensions(1080, 1920, THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
                .expect("9:16 fit"),
            (101, 180)
        );
        // Ultrawide 21:9 -> width-limited (320x135)
        assert_eq!(
            compute_aspect_fit_dimensions(3440, 1440, THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
                .expect("21:9 fit"),
            (320, 134)
        );
        // Smaller than target box -> never upscaled
        assert_eq!(
            compute_aspect_fit_dimensions(200, 100, THUMBNAIL_MAX_WIDTH, THUMBNAIL_MAX_HEIGHT)
                .expect("no upscale"),
            (200, 100)
        );

        // Full RGBA -> picker thumbnail -> PNG round-trip
        let mut rgba = vec![0_u8; 640 * 360 * 4];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [0x20, 0x80, 0xe0, 0xff];
        }
        let img = CapturedImage::new(640, 360, rgba).expect("build captured image");
        let thumb = img.to_picker_thumbnail().expect("downscale to 320x180");
        assert_eq!((thumb.width, thumb.height), (320, 180));
        let png = thumb.encode_png().expect("encode PNG");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]));
    }
}
