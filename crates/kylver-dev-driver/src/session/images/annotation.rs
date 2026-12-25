// SPDX-License-Identifier: MIT

mod application;
mod tags;

use std::io::Cursor;

use base64::prelude::*;
use image::{ImageFormat, RgbaImage, imageops};
use kylver_protocol::automation::decisions::{
    Candidate, MAX_CANDIDATES, MAX_INTENT_BYTES, Ranking, Request,
};
use rune::ElementInfo;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Capture, Code, Session};
use crate::session::observe::is_listed_role;
use tags::{Layout, Tag};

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
    intent: Option<String>,
    #[serde(default)]
    send_crop: bool,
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
    Adaptive,
}

impl Annotation {
    fn limit(&self) -> Result<usize, Code> {
        let limit = self.max_marks.unwrap_or(32);
        if !(1..=128).contains(&limit)
            || (self.strategy != Strategy::Raw && self.offset.is_some())
            || (self.strategy != Strategy::Adaptive && (self.intent.is_some() || self.send_crop))
            || self.intent.as_ref().is_some_and(|s| {
                s.len() > MAX_INTENT_BYTES || s.trim().is_empty() || s.chars().any(char::is_control)
            })
        {
            return Err(Code::InvalidArgument);
        }
        Ok(limit)
    }

    fn includes(&self, el: &ElementInfo) -> bool {
        el.key.is_some() && self.role.as_ref().is_none_or(|role| role == el.role)
    }
}

#[derive(Clone)]
struct Projection {
    native: [u32; 4],
    preview: [u32; 4],
}

impl Capture {
    fn project_controls(
        &self,
        elements: Vec<ElementInfo>,
        scale: f64,
        layout: &mut Layout,
    ) -> Vec<(ElementInfo, Projection)> {
        elements
            .into_iter()
            .filter(|el| is_listed_role(el.role))
            .filter_map(|el| {
                let bounds = self.project(el.visible, scale)?;
                layout.reserve(bounds.preview, el.key.as_deref());
                Some((el, bounds))
            })
            .collect()
    }

    fn project(&self, rect: [f32; 4], scale: f64) -> Option<Projection> {
        let raw = [
            f64::from(rect[0]) * scale,
            f64::from(rect[1]) * scale,
            f64::from(rect[0] + rect[2]) * scale,
            f64::from(rect[1] + rect[3]) * scale,
        ];
        let transformed = super::transform::forward_rect(raw, self.unrotated_size, self.transform);
        let mut native = [0; 4];
        let mut preview = [0; 4];
        for (i, size) in [self.native.width(), self.native.height()]
            .into_iter()
            .enumerate()
        {
            let start = transformed[i] - f64::from(self.offset[i]);
            let end = transformed[i + 2] - f64::from(self.offset[i]);
            let ratio = f64::from(self.preview[i]) / f64::from(size);
            let left = (start.max(0.) * ratio).floor() as u32;
            let right = ((end.min(f64::from(size)) * ratio).ceil() as u32).min(self.preview[i]);
            if left >= right {
                return None;
            }
            preview[i] = left;
            preview[i + 2] = right - left;
            // A visible outline rounds out, but only fully covered native pixels may be shared.
            native[i] = start.ceil() as u32;
            native[i + 2] = (end.min(f64::from(size)).floor() as u32).saturating_sub(native[i]);
        }
        Some(Projection { native, preview })
    }
}

#[derive(Clone)]
struct Mark {
    target: String,
    bounds: Projection,
    control: Value,
}

impl Mark {
    fn candidate(&self, id: u32) -> Candidate {
        let name = self.control["name"]
            .as_str()
            .filter(|_| self.control["name_status"] == "ok");
        Candidate {
            id,
            role: self.control["role"].as_str().unwrap_or_default().to_owned(),
            name: name.map(|x| x.split_whitespace().collect::<Vec<_>>().join(" ")),
            states: if self.control["disabled"] == true {
                vec!["disabled".into()]
            } else {
                Vec::new()
            },
            bounds_px: self.bounds.preview,
            actions: self.control["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            parent: None,
        }
    }

    fn render(mut self, image: &mut RgbaImage, capture: &mut Capture, tag: Option<Tag>) -> Value {
        capture.targets.push(self.target);
        let index = capture.targets.len();
        self.control["mark"] = json!(index);
        tags::outline(image, self.bounds.preview);
        self.control["tag_bounds_px"] = json!(tag.map(|t| t.draw(image)));
        self.control
    }
}

fn ranked(marks: &[Mark], ranking: Ranking) -> Vec<Mark> {
    ranking
        .choices
        .into_iter()
        .map(|choice| {
            let mut mark = marks[choice.id as usize - 1].clone();
            if let Some(label) = choice.suggested_label {
                mark.control["suggested_label"] = json!(label);
                mark.control["source"] = json!("model");
            }
            mark
        })
        .collect()
}

fn masked_image(image: &RgbaImage, regions: impl Iterator<Item = [u32; 4]>) -> RgbaImage {
    let mut masked = RgbaImage::new(image.width(), image.height());
    for [x, y, w, h] in regions {
        if w != 0 && h != 0 {
            let region = imageops::crop_imm(image, x, y, w, h);
            imageops::replace(&mut masked, &*region, x.into(), y.into());
        }
    }
    masked
}

fn masked_crop(capture: &Capture, marks: &[Mark]) -> Option<String> {
    let mut masked = masked_image(&capture.native, marks.iter().map(|mark| mark.bounds.native));
    let [w, h] = capture.preview;
    if masked.dimensions() != (w, h) {
        // Resampling must neither import excluded neighbors nor extend beyond the preview marks.
        let preview = imageops::resize(&masked, w, h, imageops::FilterType::Triangle);
        masked = masked_image(&preview, marks.iter().map(|mark| mark.bounds.preview));
    }
    let mut png = Cursor::new(Vec::new());
    masked.write_to(&mut png, ImageFormat::Png).ok()?;
    Some(BASE64_STANDARD.encode(png.into_inner()))
}

impl Session {
    pub(super) fn annotate(
        &mut self,
        capture: &mut Capture,
        image: &mut RgbaImage,
        options: &Annotation,
        scale: f64,
        dry_run: bool,
    ) -> Result<Value, Code> {
        let limit = options.limit()?;
        let bar_edge = self
            .desktop
            .bar_edge()
            .filter(|_| super::transform::is_normal(&capture.transform));
        let mut layout = Layout::new(capture.preview, bar_edge);
        let elements = self.desktop.elements();
        let controls = capture.project_controls(elements, scale, &mut layout);
        let (mut marks, next_offset) = self.collect_marks(controls, options, limit)?;
        let mut map = json!({"capture":capture.id,"next_offset":next_offset});
        if options.strategy == Strategy::Adaptive {
            let result = if self.dry_run || dry_run {
                Err("dry_run")
            } else {
                self.adaptive_ranking(capture, options, &marks, limit)
            };
            match result {
                Ok(ranking) => {
                    marks = ranked(&marks, ranking);
                    map["strategy"] = json!("adaptive");
                }
                Err(reason) => {
                    map["strategy"] = json!("deterministic");
                    map["fallback_reason"] = json!(reason);
                }
            }
        }
        marks.truncate(limit);
        let tags: Vec<_> = marks
            .iter()
            .enumerate()
            .map(|(i, mark)| layout.place(mark.bounds.preview, i + 1))
            .collect();
        if layout.extend(image) {
            map["content_size_px"] = json!(capture.preview);
        }
        map["marks"] = Value::Array(
            marks
                .into_iter()
                .zip(tags)
                .map(|(mark, tag)| mark.render(image, capture, tag))
                .collect(),
        );
        Ok(map)
    }

    fn adaptive_ranking(
        &mut self,
        capture: &Capture,
        options: &Annotation,
        marks: &[Mark],
        limit: usize,
    ) -> Result<Ranking, &'static str> {
        if !self.has("remote_decisions_api") {
            return Err("denied");
        }
        if !matches!(self.desktop.surface().as_str(), "bar" | "audio") {
            return Err("unsupported_surface");
        }
        if marks.is_empty() || marks.len() > MAX_CANDIDATES {
            return Err("candidate_count");
        }
        let request = Request {
            frame_id: capture.frame_id,
            semantic_revision: capture.revision,
            max_marks: limit,
            intent: options.intent.clone(),
            size_px: capture.preview,
            candidates: marks
                .iter()
                .enumerate()
                .map(|(i, mark)| mark.candidate(i as u32 + 1))
                .collect(),
            png_base64: if options.send_crop {
                masked_crop(capture, marks)
            } else {
                None
            },
        };
        self.decisions.rank(&request).ok_or("unavailable")
    }

    fn collect_marks(
        &mut self,
        mut elements: Vec<(ElementInfo, Projection)>,
        options: &Annotation,
        limit: usize,
    ) -> Result<(Vec<Mark>, Option<usize>), Code> {
        let offset = options.offset.unwrap_or(0);
        let mut skipped = 0;
        let mut next_offset = None;
        elements.retain(|(e, _)| options.includes(e));
        if options.strategy != Strategy::Raw {
            elements.sort_by(|(a, _), (b, _)| {
                a.visible[1]
                    .total_cmp(&b.visible[1])
                    .then(a.visible[0].total_cmp(&b.visible[0]))
            });
        }
        let mut marks = Vec::<Mark>::new();
        for (element, bounds) in elements {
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
            if options.strategy != Strategy::Raw && marks.iter().any(|m| m.target == target) {
                continue;
            }
            if skipped < offset {
                skipped += 1;
                continue;
            }
            if marks.len() == limit && options.strategy != Strategy::Adaptive {
                if options.strategy == Strategy::Raw {
                    next_offset = Some(offset + limit);
                }
                break;
            }
            control["bounds_px"] = json!(bounds.preview);
            control["action_gap"] = json!(control["actions"] == json!([]));
            marks.push(Mark {
                target,
                bounds,
                control,
            });
            if marks.len() > MAX_CANDIDATES {
                break;
            }
        }
        Ok((marks, next_offset))
    }
}

fn name_status(name: Option<&str>, redacted: bool) -> kylver_protocol::automation::NameStatus {
    crate::desktop::control::classify_name(name, redacted)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use image::Rgba;

    use super::*;

    fn adaptive_preview(background: Rgba<u8>) -> String {
        let mut capture = Capture {
            window: None,
            id: "test".into(),
            frame_id: 1,
            revision: 1,
            created: Instant::now(),
            native: RgbaImage::from_pixel(15, 11, background),
            offset: [3, 3],
            unrotated_size: [18, 14],
            transform: kylver_protocol::automation::geometry::Transform::Normal,
            preview: [0, 0],
            targets: Vec::new(),
            window_marks: Default::default(),
        };
        for y in 3..9 {
            for x in 9..15 {
                capture.native.put_pixel(x, y, Rgba([0, 255, 0, 255]));
            }
        }
        capture.preview_image(Some(7));
        let bounds = capture.project([8., 4., 4.25, 4.25], 1.5).expect("visible");
        assert_eq!(bounds.native, [9, 3, 6, 6]);
        assert_eq!(bounds.preview, [4, 1, 3, 4]);
        let mark = Mark {
            target: "button".into(),
            bounds,
            control: Value::Null,
        };
        masked_crop(&capture, &[mark]).expect("masked preview")
    }

    #[test]
    fn adaptive_downsampling_excludes_private_neighbors_before_filtering() {
        let png = adaptive_preview(Rgba([255, 0, 0, 255]));
        assert_eq!(png, adaptive_preview(Rgba([0, 0, 255, 255])));
        let bytes = BASE64_STANDARD.decode(png).expect("base64");
        let image = image::load_from_memory(&bytes).expect("png").to_rgba8();
        assert_eq!(image.dimensions(), (7, 5));
        assert_eq!(image.get_pixel(5, 2).0, [0, 255, 0, 255]);
        for (x, y, pixel) in image.enumerate_pixels() {
            if !(4..7).contains(&x) || !(1..5).contains(&y) {
                assert_eq!(pixel.0, [0; 4]);
            }
        }
    }
}
