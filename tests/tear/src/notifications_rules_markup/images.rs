// SPDX-License-Identifier: MIT

use kylver_services::notifications::{
    MAX_IMAGE_DATA_DIM, MAX_THUMBNAIL_DIM, NotificationImageData, RawImageData, fit_dimensions,
    is_safe_local_file_path, validate_and_downsample_image_data,
};
use std::path::Path;

pub(super) fn check(raw: &RawImageData) -> Result<(), (String, String)> {
    let res = validate_and_downsample_image_data(raw);
    if invalid_header(raw) && res.is_some() {
        return Err((
            "image-invalid-header-rejected".to_owned(),
            header_error(raw),
        ));
    }
    if let Some(img) = res {
        check_thumbnail(&img, raw)?;
        check_pixels(&img, raw)?;
    }
    check_fit_edges()
}

fn header_error(raw: &RawImageData) -> String {
    let RawImageData {
        width,
        height,
        rowstride,
        has_alpha,
        bits_per_sample,
        channels,
        ..
    } = raw;
    format!(
        "accepted invalid raw image header: w={width} h={height} stride={rowstride} alpha={has_alpha} bps={bits_per_sample} ch={channels}"
    )
}

fn invalid_header(raw: &RawImageData) -> bool {
    raw.width <= 0
        || raw.height <= 0
        || raw.width as u32 > MAX_IMAGE_DATA_DIM
        || raw.height as u32 > MAX_IMAGE_DATA_DIM
        || invalid_format(raw)
}

fn invalid_format(raw: &RawImageData) -> bool {
    raw.bits_per_sample != 8
        || !matches!(raw.channels, 3 | 4)
        || (raw.has_alpha && raw.channels != 4)
}

fn check_thumbnail(
    img: &NotificationImageData,
    raw: &RawImageData,
) -> Result<(), (String, String)> {
    let (exp_w, exp_h) = fit_dimensions(raw.width as u32, raw.height as u32, MAX_THUMBNAIL_DIM);
    if img.width != exp_w || img.height != exp_h {
        return Err((
            "image-fit-dims-match".to_owned(),
            format!(
                "downsampled dims ({}, {}) != fit_dimensions ({exp_w}, {exp_h})",
                img.width, img.height
            ),
        ));
    }
    if !bounded_thumbnail(img) {
        return Err((
            "image-dims-bounded".to_owned(),
            format!("dims out of bounds: {}x{}", img.width, img.height),
        ));
    }
    Ok(())
}

fn bounded_thumbnail(img: &NotificationImageData) -> bool {
    img.width != 0
        && img.height != 0
        && img.width <= MAX_THUMBNAIL_DIM
        && img.height <= MAX_THUMBNAIL_DIM
}

fn check_pixels(img: &NotificationImageData, raw: &RawImageData) -> Result<(), (String, String)> {
    if img.rgba.len() != (img.width as usize) * (img.height as usize) * 4 {
        return Err((
            "image-rgba-len".to_owned(),
            format!(
                "rgba len {} != {}*{}*4",
                img.rgba.len(),
                img.width,
                img.height
            ),
        ));
    }
    if !raw.has_alpha && img.rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 255) {
        return Err((
            "image-opaque-alpha-255".to_owned(),
            "has_alpha=false produced non-255 alpha byte".to_owned(),
        ));
    }
    Ok(())
}

fn invalid_fit(dw: u32, dh: u32, max_d: u32) -> bool {
    dw == 0 || dh == 0 || (max_d > 0 && (dw > max_d || dh > max_d))
}

fn check_fit_edges() -> Result<(), (String, String)> {
    for (w, h, max_d) in [
        (0, 0, 128),
        (10, 0, 128),
        (10, 10, 0),
        (2048, 1, 128),
        (1, 2048, 128),
    ] {
        let (dw, dh) = fit_dimensions(w, h, max_d);
        if invalid_fit(dw, dh, max_d) {
            return Err((
                "fit-dimensions-bounds".to_owned(),
                format!("fit_dimensions({w}, {h}, {max_d}) = ({dw}, {dh})"),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_path(raw_path: &str) -> Result<(), (String, String)> {
    let safe = is_safe_local_file_path(Path::new(raw_path));
    let must_reject = !raw_path.starts_with('/')
        || raw_path.contains('\0')
        || raw_path.chars().any(char::is_control)
        || raw_path.split('/').any(|c| c == "..")
        || forbidden_root(raw_path);
    if must_reject && safe {
        return Err((
            "path-safety-rejects-forbidden".to_owned(),
            format!("is_safe_local_file_path({raw_path:?}) returned true"),
        ));
    }
    Ok(())
}

fn forbidden_root(raw_path: &str) -> bool {
    ["/proc", "/sys", "/dev", "/etc", "/boot", "/root"]
        .iter()
        .any(|p| raw_path == *p || raw_path.starts_with(&format!("{p}/")))
}
