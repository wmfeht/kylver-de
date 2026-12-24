// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Result, ensure};
use image::{ImageFormat, RgbaImage, imageops};
use kylver_protocol::automation::geometry::Transform;
use serde_json::json;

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

pub(crate) fn ensure_supported_readback_snap(snap: &Snap) -> Result<()> {
    ensure!(
        snap.surface.is_none(),
        "nested GPU readback snap does not support surface"
    );
    ensure!(
        snap.max_width_px.is_none(),
        "nested GPU readback snap does not support max_width_px"
    );
    ensure!(
        snap.annotate.is_none(),
        "nested GPU readback snap does not support annotate overlays"
    );
    if let Some(expect) = &snap.expect {
        ensure!(
            !expect.needs_marks(),
            "nested GPU readback snap does not support mark assertions"
        );
        ensure!(
            expect.matches_viewport.is_none(),
            "nested GPU readback snap does not support matches_viewport"
        );
        ensure!(
            expect.matches_variant.is_none(),
            "nested GPU readback snap does not support matches_variant"
        );
    }
    Ok(())
}

pub(crate) fn validate_nested_snap(
    snap: &Snap,
    alias: Option<&str>,
    captures: &mut HashSet<String>,
) -> Result<()> {
    ensure_supported_readback_snap(snap)?;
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
    if expect.needs_marks() {
        out.errors
            .push("nested GPU readback snap does not support mark assertions".into());
    }
    if expect.matches_viewport.is_some() {
        out.errors
            .push("nested GPU readback snap does not support matches_viewport".into());
    }
    if expect.matches_variant.is_some() {
        out.errors
            .push("nested GPU readback snap does not support matches_variant".into());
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
    pub(crate) surface: &'a RgbaImage,
    pub(crate) image: &'a RgbaImage,
    pub(crate) crop: [u32; 4],
    pub(crate) requested_region: Option<[u32; 4]>,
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
    let safe_crop = clamp_crop(
        failure.crop,
        failure.surface.width(),
        failure.surface.height(),
    );
    save_png(dir, "surface.png", failure.surface)?;
    save_png(dir, "crop.png", failure.image)?;
    let mut bundle = json!({
        "scenario": failure.scenario,
        "variant": failure.variant,
        "backend": "nested",
        "line": failure.line,
        "reason": failure.reason,
        "expected": failure.expected,
        "actual": {
            "size_px": [failure.image.width(), failure.image.height()],
            "scale_120": failure.scale_120,
            "transform": failure.transform,
            "snap_errors": failure.errors,
        },
        "crop_px": safe_crop,
    });
    if let Some(region) = failure.requested_region {
        bundle["region_px"] = json!(region);
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut file, &bundle)?;
    file.persist(dir.join("failure.json"))?;
    Ok(())
}
