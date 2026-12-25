// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use image::RgbaImage;
use kylver_protocol::automation::command::{Annotation, Strategy};
use serde_json::{Value, json};

use super::super::{ApplicationControl, Capture, Code, check_window_annotation};
use super::name_status;
use super::tags::{self, Layout};

type Rect = [u32; 4];

struct Candidate<'a> {
    number: usize,
    control: &'a ApplicationControl,
    bounds: Rect,
}

impl ApplicationControl {
    fn is_control(&self) -> bool {
        matches!(
            self.role.as_str(),
            "button"
                | "toggle button"
                | "check box"
                | "combo box"
                | "radio button"
                | "entry"
                | "text"
                | "link"
                | "list item"
                | "menu"
                | "menu item"
                | "check menu item"
                | "radio menu item"
                | "push button menu"
                | "page tab"
                | "scroll bar"
                | "slider"
                | "spin button"
                | "table cell"
                | "table row"
                | "tree item"
        )
    }

    fn overlaps(&self, other: &Self) -> bool {
        let a = self.bounds_px.map(i64::from);
        let b = other.bounds_px.map(i64::from);
        (0..2).all(|i| a[i] < b[i] + b[i + 2] && b[i] < a[i] + a[i + 2])
    }

    fn matches(&self, options: &Annotation) -> bool {
        options.role.as_ref().is_none_or(|role| *role == self.role)
            && options
                .name_suffix
                .as_ref()
                .is_none_or(|suffix| self.name.ends_with(suffix))
    }
}

impl Candidate<'_> {
    fn click_pixel(
        &self,
        capture: &Capture,
        controls: &[ApplicationControl],
    ) -> Result<[u32; 2], Code> {
        let [x, y, w, h] = self.bounds;
        let center = [x + w / 2, y + h / 2];
        // Require the whole control in the crop and the whole preview pixel inside the control.
        let pixel = capture
            .window_mapper()
            .and_then(|mapper| mapper.native_region([center[0], center[1], 1, 1]))
            .ok_or(Code::Blocked)?
            .map(i64::from);
        let target = self.control.bounds_px.map(i64::from);
        let size = [capture.native.width(), capture.native.height()];
        for i in 0..2 {
            let start = target[i] - i64::from(capture.offset[i]);
            let end = start + target[i + 2];
            if start < 0
                || end > i64::from(size[i])
                || pixel[i] < start
                || pixel[i] + pixel[i + 2] > end
            {
                return Err(Code::Blocked);
            }
        }
        if controls.iter().any(|other| {
            !std::ptr::eq(self.control, other) && other.is_control() && self.control.overlaps(other)
        }) {
            return Err(Code::Ambiguous);
        }
        Ok(center)
    }

    fn draw(
        &self,
        capture: &Capture,
        image: &mut RgbaImage,
        layout: &mut Layout,
        labels: bool,
    ) -> Value {
        tags::outline(image, self.bounds);
        let tag = if labels {
            layout
                .place(self.bounds, self.number)
                .map(|tag| tag.draw(image))
        } else {
            None
        };
        let redacted = self.control.role == "password text";
        let name = (!redacted).then_some(self.control.name.as_str());
        json!({
            "mark": self.number, "ref": format!("a{}-{}",capture.id, self.number),
            "role": self.control.role, "name": name,
            "name_status": name_status(Some(&self.control.name), redacted),
            "bounds_px": self.bounds, "bounds_logical": self.control.bounds_px, "tag_bounds_px": tag,
            "revision": capture.revision, "actions": [], "states": [], "scroll_parent": null,
            "action_gap": true,
        })
    }
}

impl Capture {
    fn window_bounds(&self, rect: [i32; 4]) -> Option<Rect> {
        let mut bounds = [0; 4];
        for (i, size) in [self.native.width(), self.native.height()]
            .into_iter()
            .enumerate()
        {
            let start = i64::from(rect[i]) - i64::from(self.offset[i]);
            let end = (start + i64::from(rect[i + 2])).min(i64::from(size));
            let start = start.max(0);
            if start >= end {
                return None;
            }
            let scale = u64::from(self.preview[i]);
            let first = start as u64 * scale / u64::from(size);
            let last = (end as u64 * scale).div_ceil(u64::from(size));
            bounds[i] = first as u32;
            bounds[i + 2] = (last - first) as u32;
        }
        Some(bounds)
    }

    fn candidates<'a>(
        &self,
        controls: &'a [ApplicationControl],
        options: &Annotation,
        layout: &mut Layout,
    ) -> Vec<Candidate<'a>> {
        let mut candidates = Vec::new();
        let mut seen = HashSet::new();
        let mut number = 0;
        for control in controls.iter().filter(|control| control.is_control()) {
            let Some(bounds) = self.window_bounds(control.bounds_px) else {
                continue;
            };
            // Reserve and number before filtering so omitted controls retain their space and identity.
            layout.reserve(bounds, None);
            number += 1;
            if control.matches(options)
                && (options.strategy == Strategy::Raw || seen.insert(control))
            {
                candidates.push(Candidate {
                    number,
                    control,
                    bounds,
                });
            }
        }
        if options.strategy == Strategy::Deterministic {
            candidates.sort_by_key(|c| (c.bounds[1], c.bounds[0]));
        }
        candidates
    }

    pub(in crate::session::images) fn application_overlay(
        &mut self,
        image: &mut RgbaImage,
        options: &Annotation,
        controls: Vec<ApplicationControl>,
    ) -> Result<Value, Code> {
        check_window_annotation(options)?;
        let mut layout = Layout::new(self.preview, None);
        let candidates = self.candidates(&controls, options, &mut layout);
        let limit = options.max_marks.unwrap_or(32);
        let offset = options.offset.unwrap_or(0).min(candidates.len());
        let end = (offset + limit).min(candidates.len());
        let truncated = end < candidates.len();
        let next_offset = (options.strategy == Strategy::Raw && truncated).then_some(end);
        let page = &candidates[offset..end];
        self.window_marks.points = page
            .iter()
            .map(|candidate| (candidate.number, candidate.click_pixel(self, &controls)))
            .collect();
        let marks: Vec<_> = page
            .iter()
            .map(|candidate| {
                candidate.draw(self, image, &mut layout, options.labels.unwrap_or(true))
            })
            .collect();
        self.window_marks.controls = controls;
        Ok(json!({
            "capture":self.id, "source":"atspi", "strategy":options.strategy,
            "next_offset":next_offset, "truncated":truncated, "marks":marks,
        }))
    }
}

#[cfg(test)]
mod tests;
