// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use exr::math::Vec2;
use exr::prelude::{ReadChannels as _, ReadLayers as _};
use kylver_core::hdr::{
    ChromaticityXy, ColorPrimaries, DEFAULT_SDR_WHITE_NITS, Mat3, f32_to_f16_bits, mul_mat3_vec3,
    primaries_to_bt2020_matrix, rec709_to_bt2020_matrix,
};

use crate::wallpaper_hdr::{
    HdrImage, linear_bt2020_hdr_desc, sanitize_f32_non_neg, validate_hdr_dimensions,
};

#[derive(Clone, Copy)]
struct ExrMeta {
    width: u32,
    height: u32,
    pixel_count: usize,
    to_bt2020: Mat3,
    white_scale: f32,
}

impl ExrMeta {
    fn from_header(header: &exr::meta::header::Header) -> Result<Self, String> {
        let width = u32::try_from(header.layer_size.x()).map_err(|_| "EXR width overflow")?;
        let height = u32::try_from(header.layer_size.y()).map_err(|_| "EXR height overflow")?;
        let pixel_count = validate_hdr_dimensions(width, height)?;
        let white_scale = header
            .own_attributes
            .white_luminance
            .filter(|&v| v.is_finite() && v > 0.0)
            .unwrap_or(DEFAULT_SDR_WHITE_NITS);
        Ok(Self {
            width,
            height,
            pixel_count,
            to_bt2020: exr_primaries_matrix(header),
            white_scale,
        })
    }

    fn convert_pixel(&self, rgba: (f32, f32, f32, f32)) -> ([u16; 4], f32) {
        let lin = [
            sanitize_f32_non_neg(rgba.0) * self.white_scale,
            sanitize_f32_non_neg(rgba.1) * self.white_scale,
            sanitize_f32_non_neg(rgba.2) * self.white_scale,
        ];
        let bt2020 = mul_mat3_vec3(self.to_bt2020, lin).map(sanitize_f32_non_neg);
        let peak = bt2020[0].max(bt2020[1]).max(bt2020[2]);
        let alpha = if rgba.3.is_finite() {
            rgba.3.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let encoded = [
            f32_to_f16_bits(bt2020[0].clamp(0.0, 65_504.0)),
            f32_to_f16_bits(bt2020[1].clamp(0.0, 65_504.0)),
            f32_to_f16_bits(bt2020[2].clamp(0.0, 65_504.0)),
            f32_to_f16_bits(alpha),
        ];
        (encoded, peak)
    }

    fn read_into_hdr(
        self,
        chunks: exr::block::reader::Reader<BufReader<File>>,
        path: &Path,
    ) -> Result<HdrImage, String> {
        let expected_size = Vec2(self.width as usize, self.height as usize);
        let image = exr::prelude::read()
            .no_deep_data()
            .largest_resolution_level()
            .rgba_channels(
                move |resolution, _channels| {
                    if resolution == expected_size {
                        ExrAccumulator::new(expected_size.x(), self.pixel_count)
                    } else {
                        ExrAccumulator::empty()
                    }
                },
                move |accum, pos, rgba: (f32, f32, f32, f32)| {
                    let (encoded, peak) = self.convert_pixel(rgba);
                    accum.write_pixel(pos, encoded, peak);
                },
            )
            .first_valid_layer()
            .all_attributes()
            .from_chunks(chunks)
            .map_err(|err| format!("decode EXR {}: {err}", path.display()))?;
        let actual = image.layer_data.size;
        if actual != expected_size {
            return Err(format!(
                "EXR {} decoded layer size {}x{} does not match validated {}x{}",
                path.display(),
                actual.x(),
                actual.y(),
                self.width,
                self.height,
            ));
        }
        let accum = image.layer_data.channel_data.pixels;
        Ok(HdrImage {
            width: self.width,
            height: self.height,
            pixels: accum.pixels,
            color_desc: linear_bt2020_hdr_desc(accum.max_nits, accum.max_nits, 0.0),
        })
    }
}

struct ExrAccumulator {
    width: usize,
    pixels: Vec<u16>,
    max_nits: f32,
}

impl ExrAccumulator {
    fn new(width: usize, pixel_count: usize) -> Self {
        let pixels = [0, 0, 0, f32_to_f16_bits(1.0)].repeat(pixel_count);
        Self {
            width,
            pixels,
            max_nits: 0.0,
        }
    }

    fn empty() -> Self {
        Self {
            width: 0,
            pixels: Vec::new(),
            max_nits: 0.0,
        }
    }

    fn write_pixel(&mut self, pos: Vec2<usize>, rgba: [u16; 4], peak: f32) {
        if pos.x() >= self.width {
            return;
        }
        let Some(start) = pos
            .y()
            .checked_mul(self.width)
            .and_then(|row| row.checked_add(pos.x()))
            .and_then(|idx| idx.checked_mul(4))
        else {
            return;
        };
        let Some(end) = start.checked_add(4) else {
            return;
        };
        let Some(slot) = self.pixels.get_mut(start..end) else {
            return;
        };
        slot.copy_from_slice(&rgba);
        self.max_nits = self.max_nits.max(peak);
    }
}

fn header_has_readable_rgb(header: &exr::meta::header::Header) -> bool {
    if header.deep {
        return false;
    }
    let has = |target: &[u8]| {
        header
            .channels
            .list
            .iter()
            .any(|ch| ch.name.bytes() == target)
    };
    has(b"R") && has(b"G") && has(b"B")
}

fn exr_primaries_matrix(header: &exr::meta::header::Header) -> Mat3 {
    header
        .shared_attributes
        .chromaticities
        .map_or_else(rec709_to_bt2020_matrix, |c| {
            primaries_to_bt2020_matrix(ColorPrimaries {
                red: ChromaticityXy {
                    x: c.red.x(),
                    y: c.red.y(),
                },
                green: ChromaticityXy {
                    x: c.green.x(),
                    y: c.green.y(),
                },
                blue: ChromaticityXy {
                    x: c.blue.x(),
                    y: c.blue.y(),
                },
                white: ChromaticityXy {
                    x: c.white.x(),
                    y: c.white.y(),
                },
            })
        })
}

pub fn decode_exr(path: &Path) -> Result<HdrImage, String> {
    let file = File::open(path).map_err(|err| format!("open EXR {}: {err}", path.display()))?;
    let chunks = exr::block::read(BufReader::new(file), false)
        .map_err(|err| format!("read EXR metadata {}: {err}", path.display()))?;
    let header = chunks
        .headers()
        .iter()
        .find(|h| header_has_readable_rgb(h))
        .ok_or_else(|| format!("EXR {} has no readable RGB layer", path.display()))?;
    let parsed = ExrMeta::from_header(header)?;
    parsed.read_into_hdr(chunks, path)
}
