// SPDX-License-Identifier: MIT

mod readback;

#[cfg(test)]
pub(crate) use readback::HEADLESS_BG_RGBA;
pub(crate) use readback::{
    ReadbackFailure, ReadbackFrame, check_readback_snap, crop_image,
    ensure_supported_readback_snap, is_headless_placeholder, reject_placeholder_pixels, save_png,
    validate_nested_snap, write_readback_failure_bundle,
};

use std::collections::{HashMap, HashSet};

use anyhow::{Result, ensure};
use image::RgbaImage;
use kylver_protocol::automation::geometry::{CoordinateMapper, Transform};
use rune::ElementInfo;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Variant, valid_id};
use crate::session::images::transform;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Snap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_px: Option<[u32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width_px: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotate: Option<SnapAnnotation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<SnapExpect>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapAnnotation {
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_marks: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapExpect {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_px: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches_viewport: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_120: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<Transform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches_variant: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_marks: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_marks: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_tree: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_overlapping_tags: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marks: Option<Vec<MarkExpect>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unchanged_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl SnapExpect {
    fn needs_marks(&self) -> bool {
        [
            self.min_marks.is_some(),
            self.max_marks.is_some(),
            self.match_tree.is_some(),
            self.non_overlapping_tags.is_some(),
            self.marks.is_some(),
        ]
        .into_iter()
        .any(|present| present)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MarkExpect {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_tag: Option<bool>,
}

fn reject_blank_field(value: Option<&str>, field: &str) -> Result<()> {
    if let Some(text) = value {
        ensure!(!text.trim().is_empty(), "empty or blank {field}");
    }
    Ok(())
}

impl SnapAnnotation {
    fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.mode.as_str(), "interactive" | "accessibility"),
            "invalid snap annotation mode"
        );
        let strategy = self.strategy.as_deref().unwrap_or("deterministic");
        ensure!(
            matches!(strategy, "raw" | "deterministic"),
            "invalid snap annotation strategy"
        );
        ensure!(
            strategy == "raw" || self.offset.is_none(),
            "snap annotation offset requires raw strategy"
        );
        if let Some(limit) = self.max_marks {
            ensure!(
                (1..=128).contains(&limit),
                "snap max_marks must be in 1..=128"
            );
        }
        reject_blank_field(self.role.as_deref(), "snap annotation role")?;
        reject_blank_field(self.action.as_deref(), "snap annotation action")?;
        Ok(())
    }
}

impl MarkExpect {
    fn validate(&self) -> Result<()> {
        let has_field = self.role.is_some()
            || self.name.is_some()
            || self.key.is_some()
            || self.has_tag.is_some();
        ensure!(has_field, "empty mark expectation");
        ensure!(self.mark != Some(0), "mark numbers are 1-based");
        reject_blank_field(self.role.as_deref(), "mark role")?;
        reject_blank_field(self.name.as_deref(), "mark name")?;
        reject_blank_field(self.key.as_deref(), "mark key")?;
        Ok(())
    }

    fn matches(&self, entry: &Value) -> bool {
        self.mark
            .is_none_or(|n| entry["mark"].as_u64() == Some(n as u64))
            && self
                .role
                .as_deref()
                .is_none_or(|r| entry["role"].as_str() == Some(r))
            && self
                .name
                .as_deref()
                .is_none_or(|n| entry["name"].as_str() == Some(n))
            && self
                .key
                .as_deref()
                .is_none_or(|k| entry["test_key"].as_str() == Some(k))
            && self
                .has_tag
                .is_none_or(|expected| entry["tag_bounds_px"].is_array() == expected)
    }

    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(num) = self.mark {
            parts.push(format!("mark #{num}"));
        }
        if let Some(role) = &self.role {
            parts.push(format!("role={role}"));
        }
        if let Some(name) = &self.name {
            parts.push(format!("name={name:?}"));
        }
        if let Some(key) = &self.key {
            parts.push(format!("key={key}"));
        }
        if let Some(tag) = self.has_tag {
            parts.push(format!("has_tag={tag}"));
        }
        parts.join(" ")
    }
}

fn validate_region(region: [u32; 4]) -> Result<()> {
    ensure!(region[2] > 0 && region[3] > 0, "empty snap region_px");
    ensure!(
        region[0].checked_add(region[2]).is_some() && region[1].checked_add(region[3]).is_some(),
        "snap region_px overflows u32"
    );
    Ok(())
}

fn validate_expect_geometry(expect: &SnapExpect) -> Result<()> {
    if let Some([w, h]) = expect.size_px {
        ensure!(w > 0 && h > 0, "invalid expected snap size_px");
    }
    if let Some(scale) = expect.scale_120 {
        ensure!((60..=480).contains(&scale), "invalid expected scale_120");
    }
    Ok(())
}

fn validate_expect_marks(expect: &SnapExpect, annotated: bool) -> Result<()> {
    ensure!(
        !expect.needs_marks() || annotated,
        "mark assertions require snap annotate"
    );
    if let (Some(min), Some(max)) = (expect.min_marks, expect.max_marks) {
        ensure!(min <= max, "snap min_marks exceeds max_marks");
    }
    let Some(marks) = &expect.marks else {
        return Ok(());
    };
    ensure!(!marks.is_empty(), "empty expected marks list");
    marks.iter().try_for_each(MarkExpect::validate)
}

fn validate_expect(expect: &SnapExpect, annotated: bool, captures: &HashSet<String>) -> Result<()> {
    validate_expect_geometry(expect)?;
    validate_expect_marks(expect, annotated)?;
    for alias in [&expect.changed_from, &expect.unchanged_from]
        .into_iter()
        .flatten()
    {
        ensure!(
            captures.contains(alias),
            "unresolved capture alias `{alias}`"
        );
    }
    Ok(())
}

fn validate_snap_source(snap: &Snap, captures: &HashSet<String>) -> Result<()> {
    let Some(parent) = &snap.parent else {
        if let Some(surface) = &snap.surface {
            ensure!(valid_id(surface), "invalid snap surface");
        }
        return Ok(());
    };
    ensure!(
        captures.contains(parent),
        "unresolved parent capture alias `{parent}`"
    );
    ensure!(snap.surface.is_none(), "zoom snap cannot set surface");
    ensure!(
        snap.max_width_px.is_none(),
        "zoom snap cannot set max_width_px"
    );
    ensure!(snap.region_px.is_some(), "zoom snap requires region_px");
    Ok(())
}

pub(super) fn validate_snap(
    snap: &Snap,
    alias: Option<&str>,
    captures: &mut HashSet<String>,
) -> Result<()> {
    validate_snap_source(snap, captures)?;
    snap.region_px.map_or(Ok(()), validate_region)?;
    ensure!(
        snap.max_width_px != Some(0),
        "snap max_width_px must be positive"
    );
    snap.annotate
        .as_ref()
        .map_or(Ok(()), SnapAnnotation::validate)?;
    snap.expect.as_ref().map_or(Ok(()), |e| {
        validate_expect(e, snap.annotate.is_some(), captures)
    })?;
    if let Some(name) = alias {
        ensure!(
            valid_id(name) && captures.insert(name.to_owned()),
            "invalid or duplicate capture alias"
        );
    }
    Ok(())
}

pub(super) fn validate_mark_target(
    capture: &str,
    mark: usize,
    captures: &HashSet<String>,
) -> Result<()> {
    ensure!(
        captures.contains(capture),
        "unresolved capture alias `{capture}`"
    );
    ensure!(mark >= 1, "mark numbers are 1-based");
    Ok(())
}

#[derive(Clone)]
pub(crate) struct SavedCapture {
    pub(crate) id: String,
    pub(crate) image: RgbaImage,
}

pub(crate) struct CaptureMeta {
    pub(crate) unrotated_size: [u32; 2],
    pub(crate) native_size: [u32; 2],
    pub(crate) preview_size: [u32; 2],
    pub(crate) offset_px: [u32; 2],
    pub(crate) scale_120: u32,
    pub(crate) transform: Transform,
}

pub(crate) struct SnapContext<'a> {
    pub(crate) response: &'a Value,
    pub(crate) image: &'a RgbaImage,
    pub(crate) meta: &'a CaptureMeta,
    pub(crate) variant: &'a Variant,
    pub(crate) elements: &'a [ElementInfo],
    pub(crate) previous: &'a HashMap<String, SavedCapture>,
}

#[derive(Default)]
pub(crate) struct SnapOutcome {
    pub(crate) failed_mark_bounds_px: Option<[u32; 4]>,
    pub(crate) errors: Vec<String>,
}

fn read_rect(value: &Value) -> Option<[u32; 4]> {
    serde_json::from_value(value.clone()).ok()
}

fn read_f32_rect(value: &Value) -> Option<[f32; 4]> {
    serde_json::from_value(value.clone()).ok()
}

fn read_size(value: &Value) -> Option<[u32; 2]> {
    serde_json::from_value(value.clone()).ok()
}

fn rects_overlap(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[0].saturating_add(b[2])
        && b[0] < a[0].saturating_add(a[2])
        && a[1] < b[1].saturating_add(b[3])
        && b[1] < a[1].saturating_add(a[3])
}

fn tag_in_bounds([x, y, w, h]: [u32; 4], canvas: [u32; 2]) -> bool {
    w > 0 && h > 0 && x.saturating_add(w) <= canvas[0] && y.saturating_add(h) <= canvas[1]
}

fn push_mismatch<T: PartialEq + std::fmt::Debug>(
    out: &mut SnapOutcome,
    label: &str,
    expected: Option<T>,
    actual: Option<T>,
) {
    if let Some(exp) = expected
        && actual.as_ref() != Some(&exp)
    {
        out.errors
            .push(format!("expected {label} {exp:?}, got {actual:?}"));
    }
}

fn check_dimensions(expect: &SnapExpect, ctx: &SnapContext<'_>, out: &mut SnapOutcome) {
    let actual_size = read_size(&ctx.response["size_px"]);
    push_mismatch(out, "size_px", expect.size_px, actual_size);
    if expect.matches_viewport != Some(true) {
        return;
    }
    let expected_disp = transform::displayed_size(ctx.meta.unrotated_size, ctx.meta.transform);
    let content_size = read_size(&ctx.response["control_map"]["content_size_px"]).or(actual_size);
    push_mismatch(
        out,
        "viewport content size",
        Some(expected_disp),
        content_size,
    );
}

fn check_scale_transform(expect: &SnapExpect, ctx: &SnapContext<'_>, out: &mut SnapOutcome) {
    let actual_scale = ctx.response["scale_120"].as_u64().map(|v| v as u32);
    let actual_transform: Option<Transform> =
        serde_json::from_value(ctx.response["transform"].clone()).ok();
    push_mismatch(out, "scale_120", expect.scale_120, actual_scale);
    push_mismatch(out, "transform", expect.transform, actual_transform);
    if expect.matches_variant != Some(true) {
        return;
    }
    let expected_scale = (ctx.variant.scale * 120.0).round() as u32;
    push_mismatch(out, "variant scale_120", Some(expected_scale), actual_scale);
    push_mismatch(
        out,
        "variant transform",
        Some(ctx.variant.transform),
        actual_transform,
    );
}

fn check_tag_collisions(
    num: u64,
    tag: [u32; 4],
    placed: &[(u64, [u32; 4])],
    out: &mut SnapOutcome,
) {
    for &(other_num, other) in placed {
        if rects_overlap(tag, other) {
            out.errors.push(format!(
                "tag #{num} {tag:?} overlaps tag #{other_num} {other:?}"
            ));
        }
    }
}

fn check_non_overlapping_tags(marks: &[Value], canvas: [u32; 2], out: &mut SnapOutcome) {
    let mut placed = Vec::new();
    for entry in marks {
        let Some(tag) = read_rect(&entry["tag_bounds_px"]) else {
            continue;
        };
        let num = entry["mark"].as_u64().unwrap_or(0);
        if !tag_in_bounds(tag, canvas) {
            out.errors.push(format!(
                "tag #{num} bounds {tag:?} exceed canvas {canvas:?}"
            ));
            continue;
        }
        check_tag_collisions(num, tag, &placed, out);
        placed.push((num, tag));
    }
}

fn expected_projected_bounds(meta: &CaptureMeta, visible: [f32; 4]) -> Option<[u32; 4]> {
    let scale = f64::from(meta.scale_120) / 120.0;
    let raw = [
        f64::from(visible[0]) * scale,
        f64::from(visible[1]) * scale,
        f64::from(visible[0] + visible[2]) * scale,
        f64::from(visible[1] + visible[3]) * scale,
    ];
    let transformed = transform::forward_rect(raw, meta.unrotated_size, meta.transform);
    let mut preview = [0_u32; 4];
    for (axis, native_len) in meta.native_size.into_iter().enumerate() {
        let start = transformed[axis] - f64::from(meta.offset_px[axis]);
        let end = transformed[axis + 2] - f64::from(meta.offset_px[axis]);
        let ratio = f64::from(meta.preview_size[axis]) / f64::from(native_len);
        let left = (start.max(0.0) * ratio).floor() as u32;
        let right =
            ((end.min(f64::from(native_len)) * ratio).ceil() as u32).min(meta.preview_size[axis]);
        if left >= right {
            return None;
        }
        preview[axis] = left;
        preview[axis + 2] = right - left;
    }
    Some(preview)
}

fn matches_element_rect(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 1e-2)
}

fn verify_mark_inverse_point(meta: &CaptureMeta, bounds_px: [u32; 4], visible: [f32; 4]) -> bool {
    let disp = transform::displayed_size(meta.unrotated_size, meta.transform);
    let Some(mapper) =
        CoordinateMapper::new([0.0, 0.0], meta.scale_120, meta.transform, disp, disp)
    else {
        return false;
    };
    let native_center = std::array::from_fn(|axis| {
        let doubled = u64::from(bounds_px[axis]) * 2 + u64::from(bounds_px[axis + 2]);
        let offset =
            doubled * u64::from(meta.native_size[axis]) / (u64::from(meta.preview_size[axis]) * 2);
        meta.offset_px[axis]
            .saturating_add(offset as u32)
            .min(disp[axis].saturating_sub(1))
    });
    let Some(point) = mapper.pixel_center_logical(native_center) else {
        return false;
    };
    let tol = 120.0 / f64::from(meta.scale_120) * 2.0;
    point[0] >= f64::from(visible[0]) - tol
        && point[0] <= f64::from(visible[0] + visible[2]) + tol
        && point[1] >= f64::from(visible[1]) - tol
        && point[1] <= f64::from(visible[1] + visible[3]) + tol
}

fn fail_mark(out: &mut SnapOutcome, bounds_px: [u32; 4], message: String) {
    out.failed_mark_bounds_px.get_or_insert(bounds_px);
    out.errors.push(message);
}

fn verify_single_mark(
    expected_num: usize,
    entry: &Value,
    ctx: &SnapContext<'_>,
    out: &mut SnapOutcome,
) {
    if entry["mark"].as_u64() != Some(expected_num as u64) {
        out.errors.push(format!(
            "expected sequential mark #{expected_num}, got {}",
            entry["mark"]
        ));
    }
    let (Some(bounds_logical), Some(bounds_px)) = (
        read_f32_rect(&entry["bounds_logical"]),
        read_rect(&entry["bounds_px"]),
    ) else {
        out.errors
            .push(format!("mark #{expected_num} missing bounds"));
        return;
    };
    let (role, key, name) = (
        entry["role"].as_str(),
        entry["test_key"].as_str(),
        entry["name"].as_str(),
    );
    let Some(el) = ctx.elements.iter().find(|el| {
        key.is_some_and(|k| el.key.as_deref() == Some(k))
            && Some(el.role) == role
            && matches_element_rect(el.visible, bounds_logical)
    }) else {
        fail_mark(
            out,
            bounds_px,
            format!(
                "mark #{expected_num} ({role:?} {name:?} key={key:?}) does not match Rune tree"
            ),
        );
        return;
    };
    if entry["name_status"] == "ok" && el.accessible_name.as_deref() != name {
        fail_mark(
            out,
            bounds_px,
            format!(
                "mark #{expected_num} label {name:?} disagrees with Rune tree {:?}",
                el.accessible_name
            ),
        );
    }
    let projected = expected_projected_bounds(ctx.meta, el.visible);
    if projected != Some(bounds_px) {
        fail_mark(
            out,
            bounds_px,
            format!("mark #{expected_num} bounds_px {bounds_px:?} != projected {projected:?}"),
        );
    }
    if !verify_mark_inverse_point(ctx.meta, bounds_px, el.visible) {
        fail_mark(
            out,
            bounds_px,
            format!(
                "mark #{expected_num} center pixel failed inverse transform into {:?}",
                el.visible
            ),
        );
    }
}

fn check_mark_counts(expect: &SnapExpect, count: usize, out: &mut SnapOutcome) {
    if let Some(min) = expect.min_marks
        && count < min
    {
        out.errors
            .push(format!("expected at least {min} marks, got {count}"));
    }
    if let Some(max) = expect.max_marks
        && count > max
    {
        out.errors
            .push(format!("expected at most {max} marks, got {count}"));
    }
}

fn check_expected_marks(expected: &[MarkExpect], marks: &[Value], out: &mut SnapOutcome) {
    for item in expected {
        if marks.iter().any(|entry| item.matches(entry)) {
            continue;
        }
        let near = item
            .mark
            .and_then(|n| marks.iter().find(|e| e["mark"].as_u64() == Some(n as u64)))
            .and_then(|e| read_rect(&e["bounds_px"]));
        if let Some(rect) = near {
            out.failed_mark_bounds_px.get_or_insert(rect);
        }
        out.errors
            .push(format!("missing expected mark ({})", item.describe()));
    }
}

fn check_mark_tags(
    expect: &SnapExpect,
    marks: &[Value],
    ctx: &SnapContext<'_>,
    out: &mut SnapOutcome,
) {
    if expect.non_overlapping_tags != Some(true) {
        return;
    }
    match read_size(&ctx.response["size_px"]) {
        Some(canvas) => check_non_overlapping_tags(marks, canvas, out),
        None => out
            .errors
            .push("missing size_px for tag bounds check".into()),
    }
}

fn check_marks(expect: &SnapExpect, ctx: &SnapContext<'_>, out: &mut SnapOutcome) {
    let Some(marks) = ctx.response["control_map"]["marks"].as_array() else {
        if expect.needs_marks() {
            out.errors.push("missing control_map.marks".into());
        }
        return;
    };
    check_mark_counts(expect, marks.len(), out);
    check_mark_tags(expect, marks, ctx, out);
    if expect.match_tree == Some(true) {
        for (idx, entry) in marks.iter().enumerate() {
            verify_single_mark(idx + 1, entry, ctx, out);
        }
    }
    if let Some(expected_marks) = &expect.marks {
        check_expected_marks(expected_marks, marks, out);
    }
}

fn check_pixel_relation(
    alias: Option<&str>,
    expect_change: bool,
    ctx: &SnapContext<'_>,
    out: &mut SnapOutcome,
) {
    let Some(alias) = alias else {
        return;
    };
    let Some(prev) = ctx.previous.get(alias) else {
        out.errors.push(format!("missing capture alias `{alias}`"));
        return;
    };
    let changed = prev.image != *ctx.image;
    if expect_change && !changed {
        out.errors
            .push(format!("expected pixels to change from `{alias}`"));
    } else if !expect_change && changed {
        out.errors
            .push(format!("expected pixels unchanged from `{alias}`"));
    }
}

pub(crate) fn check_snap(expect: &SnapExpect, ctx: &SnapContext<'_>) -> SnapOutcome {
    let mut out = SnapOutcome::default();
    check_dimensions(expect, ctx, &mut out);
    check_scale_transform(expect, ctx, &mut out);
    check_marks(expect, ctx, &mut out);
    check_pixel_relation(expect.changed_from.as_deref(), true, ctx, &mut out);
    check_pixel_relation(expect.unchanged_from.as_deref(), false, ctx, &mut out);
    out
}
