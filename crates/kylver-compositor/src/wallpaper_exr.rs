// SPDX-License-Identifier: MIT

use std::path::Path;

use exr::prelude::{ReadChannels as _, ReadLayers as _};
use kylver_core::hdr::{
    ChromaticityXy, ColorPrimaries, DEFAULT_SDR_WHITE_NITS, Mat3, mul_mat3_vec3,
    primaries_to_bt2020_matrix, rec709_to_bt2020_matrix,
};

use crate::wallpaper_hdr::{
    HdrImage, linear_bt2020_hdr_desc, pack_f16_rgba, sanitize_f32_non_neg, validate_hdr_dimensions,
};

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

    fn read_pixels(&self, path: &Path) -> Result<Vec<[f32; 4]>, String> {
        let width = self.width as usize;
        let pixel_count = self.pixel_count;
        let image = exr::prelude::read()
            .no_deep_data()
            .largest_resolution_level()
            .rgba_channels(
                move |_resolution, _channels| vec![[0.0_f32, 0.0, 0.0, 1.0]; pixel_count],
                move |pixels, pos, (r, g, b, a): (f32, f32, f32, f32)| {
                    if let Some(slot) = pixels.get_mut(pos.y() * width + pos.x()) {
                        *slot = [r, g, b, a];
                    }
                },
            )
            .first_valid_layer()
            .all_attributes()
            .from_file(path)
            .map_err(|err| format!("decode EXR {}: {err}", path.display()))?;
        Ok(image.layer_data.channel_data.pixels)
    }

    fn convert(&self, raw: Vec<[f32; 4]>) -> HdrImage {
        let mut pixels = Vec::with_capacity(self.pixel_count * 4);
        let mut max_nits = 0.0_f32;
        for px in raw {
            let lin = [
                sanitize_f32_non_neg(px[0]) * self.white_scale,
                sanitize_f32_non_neg(px[1]) * self.white_scale,
                sanitize_f32_non_neg(px[2]) * self.white_scale,
            ];
            let bt2020 = mul_mat3_vec3(self.to_bt2020, lin).map(sanitize_f32_non_neg);
            max_nits = max_nits.max(bt2020[0].max(bt2020[1]).max(bt2020[2]));
            let alpha = if px[3].is_finite() {
                px[3].clamp(0.0, 1.0)
            } else {
                1.0
            };
            pack_f16_rgba(bt2020, alpha, &mut pixels);
        }
        HdrImage {
            width: self.width,
            height: self.height,
            pixels,
            color_desc: linear_bt2020_hdr_desc(max_nits, max_nits, 0.0),
        }
    }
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
    let meta = exr::meta::MetaData::read_from_file(path, false)
        .map_err(|err| format!("read EXR metadata {}: {err}", path.display()))?;
    let header = meta
        .headers
        .first()
        .ok_or_else(|| format!("EXR {} has no headers", path.display()))?;
    let parsed = ExrMeta::from_header(header)?;
    let raw = parsed.read_pixels(path)?;
    Ok(parsed.convert(raw))
}
