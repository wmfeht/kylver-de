// SPDX-License-Identifier: MIT

use image::{Rgba, RgbaImage};
use rune::ElementInfo;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Capture, Code, Session};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Annotation {
    mode: Mode,
    #[serde(default)]
    strategy: Strategy,
    max_marks: Option<usize>,
    offset: Option<usize>,
    role: Option<String>,
    action: Option<String>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Interactive,
    Accessibility,
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Strategy {
    Raw,
    #[default]
    Deterministic,
}

impl Annotation {
    fn includes(&self, el: &ElementInfo) -> bool {
        el.key.is_some()
            && matches!(el.role, "button" | "slider" | "checkbox" | "switch")
            && self.role.as_ref().is_none_or(|role| role == el.role)
    }
}

impl Capture {
    fn project(&self, rect: [f32; 4], scale: f64) -> Option<[u32; 4]> {
        let mut bounds = [0; 4];
        for (i, size) in [self.native.width(), self.native.height()]
            .into_iter()
            .enumerate()
        {
            let start = f64::from(rect[i]) * scale - f64::from(self.offset[i]);
            let end = start + f64::from(rect[i + 2]) * scale;
            let ratio = f64::from(self.preview[i]) / f64::from(size);
            let left = (start.max(0.) * ratio).floor() as u32;
            let right = ((end.min(f64::from(size)) * ratio).ceil() as u32).min(self.preview[i]);
            if left >= right {
                return None;
            }
            bounds[i] = left;
            bounds[i + 2] = right - left;
        }
        Some(bounds)
    }
}

impl Session {
    pub(super) fn annotate(
        &mut self,
        capture: &mut Capture,
        image: &mut RgbaImage,
        options: &Annotation,
        scale: f64,
    ) -> Result<Value, Code> {
        let limit = options.max_marks.unwrap_or(32);
        if !(1..=128).contains(&limit) {
            return Err(Code::InvalidArgument);
        }
        if options.strategy != Strategy::Raw && options.offset.is_some() {
            return Err(Code::InvalidArgument);
        }
        let offset = options.offset.unwrap_or(0);
        let mut skipped = 0;
        let mut next_offset = None;
        let mut elements = self.desktop.elements();
        elements.retain(|e| options.includes(e));
        if options.strategy == Strategy::Deterministic {
            elements.sort_by(|a, b| {
                a.visible[1]
                    .total_cmp(&b.visible[1])
                    .then(a.visible[0].total_cmp(&b.visible[0]))
            });
        }
        let mut marks = Vec::new();
        for element in elements {
            let Some(bounds) = capture.project(element.visible, scale) else {
                continue;
            };
            let mut control = self.control(&element)?;
            let target = control["ref"].as_str().ok_or(Code::Internal)?.to_owned();
            let actions = control["actions"].as_array().ok_or(Code::Internal)?;
            if options.mode == Mode::Interactive && actions.is_empty() {
                continue;
            }
            if options
                .action
                .as_ref()
                .is_some_and(|a| !actions.iter().any(|item| item == a))
            {
                continue;
            }
            if options.strategy == Strategy::Deterministic && capture.targets.contains(&target) {
                continue;
            }
            if skipped < offset {
                skipped += 1;
                continue;
            }
            if marks.len() == limit {
                if options.strategy == Strategy::Raw {
                    next_offset = Some(offset + limit);
                }
                break;
            }
            capture.targets.push(target);
            let mark = capture.targets.len();
            control["mark"] = json!(mark);
            control["bounds_px"] = json!(bounds);
            control["states"] = if element.disabled {
                json!(["disabled"])
            } else {
                json!([])
            };
            control["name_status"] = json!(name_status(element.accessible_name.as_deref()));
            control["action_gap"] = json!(control["actions"] == json!([]));
            marks.push(control);
            draw(image, bounds, mark);
        }
        Ok(json!({"capture":capture.id,"marks":marks,"next_offset":next_offset}))
    }
}

fn name_status(name: Option<&str>) -> &'static str {
    let name = name.unwrap_or_default().trim();
    if name.is_empty() {
        return "missing";
    }
    let icon_only = name.chars().all(|c| {
        c.is_whitespace()
            || matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}')
    });
    if icon_only { "icon-only" } else { "ok" }
}

const ACCENT: Rgba<u8> = Rgba([255, 198, 28, 255]);
const INK: Rgba<u8> = Rgba([17, 22, 37, 255]);
const DIGITS: [u16; 10] = [
    0b111_101_101_101_111,
    0b010_110_010_010_111,
    0b111_001_111_100_111,
    0b111_001_111_001_111,
    0b101_101_111_001_001,
    0b111_100_111_001_111,
    0b111_100_111_101_111,
    0b111_001_001_001_001,
    0b111_101_111_101_111,
    0b111_101_111_001_111,
];

fn draw(image: &mut RgbaImage, [x, y, w, h]: [u32; 4], mark: usize) {
    for px in x..x + w {
        image.put_pixel(px, y, ACCENT);
        image.put_pixel(px, y + h - 1, ACCENT);
    }
    for py in y..y + h {
        image.put_pixel(x, py, ACCENT);
        image.put_pixel(x + w - 1, py, ACCENT);
    }
    let text = mark.to_string();
    let width = 8 * text.len() as u32 + 2;
    let left = x.min(image.width().saturating_sub(width));
    let top = if y >= 19 {
        for py in y - 5..y {
            image.put_pixel(x, py, ACCENT);
        }
        y - 19
    } else {
        y.min(image.height().saturating_sub(14))
    };
    for py in top..(top + 14).min(image.height()) {
        for px in left..(left + width).min(image.width()) {
            image.put_pixel(px, py, ACCENT);
        }
    }
    for (i, digit) in text.bytes().enumerate() {
        let bits = DIGITS[(digit - b'0') as usize];
        for row in 0..10 {
            for col in 0..6 {
                if bits & (1 << (14 - (row / 2 * 3 + col / 2))) != 0
                    && let Some(pixel) =
                        image.get_pixel_mut_checked(left + 2 + i as u32 * 8 + col, top + 2 + row)
                {
                    *pixel = INK;
                }
            }
        }
    }
}
