// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Result, ensure};
use image::{ImageFormat, RgbaImage, imageops};
use kylver_protocol::automation::geometry::Transform;
use serde_json::{Value, json};

use super::{SavedCapture, Snap, SnapExpect, SnapOutcome, push_mismatch, validate_snap};

pub(crate) const HEADLESS_BG_RGBA: [u8; 4] = [15, 18, 26, 255];

pub(crate) fn is_headless_placeholder(image: &RgbaImage) -> bool {
    let raw = image.as_raw();
    !raw.is_empty()
        && raw.len().is_multiple_of(4)
        && raw
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| *px == HEADLESS_BG_RGBA)
}

pub(crate) fn reject_placeholder_pixels(image: &RgbaImage) -> Result<()> {
    ensure!(
        !is_headless_placeholder(image),
        "headless placeholder pixels cannot satisfy visual assertions"
    );
    Ok(())
}

pub(crate) fn validate_nested_snap(
    snap: &Snap,
    alias: Option<&str>,
    captures: &mut HashSet<String>,
) -> Result<()> {
    ensure!(
        snap.annotate.is_none(),
        "nested GPU readback snap does not support annotate overlays"
    );
    ensure!(
        snap.expect
            .as_ref()
            .is_none_or(|expect| !expect.needs_marks()),
        "nested GPU readback snap does not support mark assertions"
    );
    validate_snap(snap, alias, captures)
}

pub(crate) fn crop_image(image: &RgbaImage, region: [u32; 4]) -> Result<RgbaImage> {
    let [x, y, w, h] = region;
    ensure!(w > 0 && h > 0, "empty snap region_px");
    let right = x
        .checked_add(w)
        .filter(|&end| end <= image.width())
        .ok_or_else(|| anyhow::anyhow!("snap region_px exceeds image width"))?;
    let bottom = y
        .checked_add(h)
        .filter(|&end| end <= image.height())
        .ok_or_else(|| anyhow::anyhow!("snap region_px exceeds image height"))?;
    Ok(imageops::crop_imm(image, x, y, right - x, bottom - y).to_image())
}

pub(crate) struct ReadbackFrame<'a> {
    pub(crate) image: &'a RgbaImage,
    pub(crate) scale_120: u32,
    pub(crate) transform: Transform,
}

fn check_readback_relation(
    alias: Option<&str>,
    expect_change: bool,
    image: &RgbaImage,
    previous: &HashMap<String, SavedCapture>,
) -> Option<String> {
    let alias = alias?;
    let Some(prev) = previous.get(alias) else {
        return Some(format!("missing capture alias `{alias}`"));
    };
    let changed = prev.image != *image;
    if expect_change && !changed {
        return Some(format!("expected pixels to change from `{alias}`"));
    }
    if !expect_change && changed {
        return Some(format!("expected pixels unchanged from `{alias}`"));
    }
    None
}

pub(crate) fn check_readback_snap(
    expect: &SnapExpect,
    frame: &ReadbackFrame<'_>,
    previous: &HashMap<String, SavedCapture>,
) -> SnapOutcome {
    let mut out = SnapOutcome::default();
    if is_headless_placeholder(frame.image) {
        out.errors
            .push("headless placeholder pixels cannot satisfy visual assertions".into());
        return out;
    }
    if expect.needs_marks() {
        out.errors
            .push("nested GPU readback snap does not support mark assertions".into());
    }
    push_mismatch(
        &mut out,
        "size_px",
        expect.size_px,
        Some([frame.image.width(), frame.image.height()]),
    );
    push_mismatch(
        &mut out,
        "scale_120",
        expect.scale_120,
        Some(frame.scale_120),
    );
    push_mismatch(
        &mut out,
        "transform",
        expect.transform,
        Some(frame.transform),
    );
    for (alias, expect_change) in [
        (expect.changed_from.as_deref(), true),
        (expect.unchanged_from.as_deref(), false),
    ] {
        if let Some(err) = check_readback_relation(alias, expect_change, frame.image, previous) {
            out.errors.push(err);
        }
    }
    out
}

pub(crate) fn save_png(dir: &Path, name: &str, pixels: &RgbaImage) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    pixels.write_to(&mut file, ImageFormat::Png)?;
    file.persist(dir.join(name))?;
    Ok(())
}

pub(crate) struct ReadbackFailure<'a> {
    pub(crate) scenario: &'a str,
    pub(crate) variant: &'a str,
    pub(crate) line: usize,
    pub(crate) reason: &'a str,
    pub(crate) expected: &'a SnapExpect,
    pub(crate) image: &'a RgbaImage,
    pub(crate) crop: [u32; 4],
    pub(crate) scale_120: u32,
    pub(crate) transform: Transform,
    pub(crate) errors: &'a [String],
}

fn clamp_crop(crop: [u32; 4], max_w: u32, max_h: u32) -> [u32; 4] {
    let [x, y, w, h] = crop;
    let fits = w > 0 && h > 0 && x.saturating_add(w) <= max_w && y.saturating_add(h) <= max_h;
    if fits { crop } else { [0, 0, max_w, max_h] }
}

pub(crate) fn write_readback_failure_bundle(
    dir: &Path,
    failure: &ReadbackFailure<'_>,
) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let max_w = failure.image.width();
    let max_h = failure.image.height();
    let safe_crop = clamp_crop(failure.crop, max_w, max_h);
    save_png(dir, "surface.png", failure.image)?;
    save_png(
        dir,
        "crop.png",
        &imageops::crop_imm(
            failure.image,
            safe_crop[0],
            safe_crop[1],
            safe_crop[2],
            safe_crop[3],
        )
        .to_image(),
    )?;
    let bundle = json!({
        "scenario": failure.scenario,
        "variant": failure.variant,
        "backend": "nested",
        "line": failure.line,
        "reason": failure.reason,
        "expected": failure.expected,
        "actual": {
            "size_px": [max_w, max_h],
            "scale_120": failure.scale_120,
            "transform": failure.transform,
            "snap_errors": failure.errors,
        },
        "crop_px": safe_crop,
    });
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut file, &bundle)?;
    file.persist(dir.join("failure.json"))?;
    Ok(())
}

pub(crate) fn parse_snap_step(value: &Value) -> Result<Snap> {
    Ok(serde_json::from_value(value.clone())?)
}
