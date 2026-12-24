// SPDX-License-Identifier: MIT

use std::path::Path;

use anyhow::Result;
use image::{ImageFormat, RgbaImage, imageops};
use rune::ElementInfo;
use serde_json::json;

use super::{Predicate, Replay, Run, Step};

fn save_png(dir: &Path, name: &str, pixels: &RgbaImage) -> Result<()> {
    let mut image = tempfile::NamedTempFile::new_in(dir)?;
    pixels.write_to(&mut image, ImageFormat::Png)?;
    image.persist(dir.join(name))?;
    Ok(())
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
                let mut controls = self.desktop.elements();
                controls.retain(|el| {
                    el.key.is_some()
                        && el.key.as_deref() != Some("luau-panel-backdrop")
                        && matches!(el.role, "button" | "slider" | "checkbox" | "switch")
                });
                controls
            }
        };
        let scale = self.desktop.image_geometry().1 as f32 / 120.;
        let mut left = pixels.width();
        let mut top = pixels.height();
        let mut right = 0;
        let mut bottom = 0;
        for element in &elements {
            let [x, y, w, h] = element.visible;
            left = left.min(((x * scale) as u32).saturating_sub(12));
            top = top.min(((y * scale) as u32).saturating_sub(12));
            right = right.max((((x + w) * scale).ceil() as u32).saturating_add(12));
            bottom = bottom.max((((y + h) * scale).ceil() as u32).saturating_add(12));
        }
        right = right.min(pixels.width());
        bottom = bottom.min(pixels.height());
        if left >= right || top >= bottom {
            return [0, 0, pixels.width(), pixels.height()];
        }
        [left, top, right - left, bottom - top]
    }

    pub(super) fn failure(&self, dir: &Path, ctx: &FailureContext<'_>) -> Result<()> {
        let FailureContext { run, line, reason } = *ctx;
        std::fs::create_dir_all(dir)?;
        let mut actual = self.desktop.observation();
        let step = &run.steps[line - 2];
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
                actual["resolution"] = self.desktop.selector_evidence(&selector);
                self.desktop.find(&selector).ok().flatten()
            }),
            _ => None,
        };
        let expected = match step {
            Step::Wait { wait, .. } | Step::Expect { expect: wait, .. } => json!(wait),
            _ => json!(step),
        };
        let pixels = self.desktop.pixels()?;
        let crop @ [x, y, w, h] = self.crop(&pixels, target);
        save_png(dir, "surface.png", &pixels)?;
        save_png(
            dir,
            "crop.png",
            &imageops::crop_imm(&pixels, x, y, w, h).to_image(),
        )?;
        let bundle = json!({
            "scenario":run.scenario, "fixture":run.fixture.as_str(),"variant":run.variant,
            "line":line, "reason":reason,"trace":self.trace,"aliases":self.devices,
            "expected":expected,"actual":actual,"last_recipient":self.desktop.recipient,
            "control_aliases":self.controls,
            "crop_px":crop
        });
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, &bundle)?;
        file.persist(dir.join("failure.json"))?;
        Ok(())
    }
}
