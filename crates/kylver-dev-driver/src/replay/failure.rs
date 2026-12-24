// SPDX-License-Identifier: MIT

use std::path::Path;

use anyhow::Result;
use image::{ImageFormat, RgbaImage, imageops};
use rune::ElementInfo;
use serde_json::{Value, json};

use super::{Predicate, Replay, Run, Step};

pub(super) struct SnapFailure {
    pub(super) image: RgbaImage,
    pub(super) failed_mark_bounds_px: Option<[u32; 4]>,
    pub(super) response: Value,
    pub(super) errors: Vec<String>,
}

fn save_png(dir: &Path, name: &str, pixels: &RgbaImage) -> Result<()> {
    let mut image = tempfile::NamedTempFile::new_in(dir)?;
    pixels.write_to(&mut image, ImageFormat::Png)?;
    image.persist(dir.join(name))?;
    Ok(())
}

fn pad_rect([x, y, w, h]: [u32; 4], canvas: [u32; 2], pad: u32) -> [u32; 4] {
    let left = x.saturating_sub(pad);
    let top = y.saturating_sub(pad);
    let right = x.saturating_add(w).saturating_add(pad).min(canvas[0]);
    let bottom = y.saturating_add(h).saturating_add(pad).min(canvas[1]);
    if left >= right || top >= bottom {
        return [0, 0, canvas[0], canvas[1]];
    }
    [left, top, right - left, bottom - top]
}

fn crop_from_rects(rects: impl Iterator<Item = [u32; 4]>, canvas: [u32; 2]) -> [u32; 4] {
    let mut left = canvas[0];
    let mut top = canvas[1];
    let mut right = 0;
    let mut bottom = 0;
    for [x, y, w, h] in rects {
        left = left.min(x.saturating_sub(12));
        top = top.min(y.saturating_sub(12));
        right = right.max(x.saturating_add(w).saturating_add(12));
        bottom = bottom.max(y.saturating_add(h).saturating_add(12));
    }
    right = right.min(canvas[0]);
    bottom = bottom.min(canvas[1]);
    if left >= right || top >= bottom {
        return [0, 0, canvas[0], canvas[1]];
    }
    [left, top, right - left, bottom - top]
}

fn snap_crop(failure: &SnapFailure) -> [u32; 4] {
    let canvas = [failure.image.width(), failure.image.height()];
    if let Some(rect) = failure.failed_mark_bounds_px {
        return pad_rect(rect, canvas, 12);
    }
    let marks = failure.response["control_map"]["marks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["test_key"] != "luau-panel-backdrop")
        .filter_map(|entry| serde_json::from_value::<[u32; 4]>(entry["bounds_px"].clone()).ok());
    crop_from_rects(marks, canvas)
}

pub(super) struct FailureContext<'a> {
    pub(super) run: &'a Run,
    pub(super) line: usize,
    pub(super) reason: &'a str,
}

impl Replay {
    fn crop(&self, pixels: &RgbaImage, target: Option<ElementInfo>) -> [u32; 4] {
        let elements = match target {
            Some(element) => vec![element],
            None => {
                let mut controls = self.desktop().elements();
                controls.retain(|el| {
                    el.key.is_some()
                        && el.key.as_deref() != Some("luau-panel-backdrop")
                        && matches!(el.role, "button" | "slider" | "checkbox" | "switch")
                });
                controls
            }
        };
        let scale = self.desktop().image_geometry().1 as f32 / 120.;
        let rects = elements.iter().map(|element| {
            let [x, y, w, h] = element.visible;
            [
                (x * scale) as u32,
                (y * scale) as u32,
                ((x + w) * scale).ceil() as u32 - (x * scale) as u32,
                ((y + h) * scale).ceil() as u32 - (y * scale) as u32,
            ]
        });
        crop_from_rects(rects, [pixels.width(), pixels.height()])
    }

    pub(super) fn failure(&self, dir: &Path, ctx: &FailureContext<'_>) -> Result<()> {
        let FailureContext { run, line, reason } = *ctx;
        std::fs::create_dir_all(dir)?;
        let mut actual = self.desktop().observation();
        let step = &run.steps[line - 2];
        let (pixels, crop) = if let Some(snap) = &self.last_snap_failure {
            actual["snap"] = snap.response.clone();
            actual["snap_errors"] = json!(snap.errors);
            (snap.image.clone(), snap_crop(snap))
        } else {
            let target = match step {
                Step::Click { click: target }
                | Step::Reveal { reveal: target }
                | Step::Wait {
                    wait: Predicate::Visible { visible: target },
                    ..
                }
                | Step::Expect {
                    expect: Predicate::Visible { visible: target },
                    ..
                } => self.resolve_target(target).ok().and_then(|selector| {
                    actual["resolution"] = self.desktop().selector_evidence(&selector);
                    self.desktop().find(&selector).ok().flatten()
                }),
                _ => None,
            };
            let pixels = self.desktop().pixels()?;
            let crop = self.crop(&pixels, target);
            (pixels, crop)
        };
        let expected = match step {
            Step::Wait { wait, .. } | Step::Expect { expect: wait, .. } => json!(wait),
            Step::Snap { snap, .. } => json!(snap),
            _ => json!(step),
        };
        let [x, y, w, h] = crop;
        save_png(dir, "surface.png", &pixels)?;
        save_png(
            dir,
            "crop.png",
            &imageops::crop_imm(&pixels, x, y, w, h).to_image(),
        )?;
        let bundle = json!({
            "scenario":run.scenario, "fixture":run.fixture.as_str(),"variant":run.variant,
            "line":line, "reason":reason,"trace":self.trace,"aliases":self.devices,
            "expected":expected,"actual":actual,"last_recipient":self.desktop().recipient,
            "control_aliases":self.controls,
            "crop_px":crop
        });
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, &bundle)?;
        file.persist(dir.join("failure.json"))?;
        Ok(())
    }
}
