// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Read;
use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;
use std::time::Instant;

use kylver_protocol::automation::{Delivery, ErrorCode, ImageDescriptor};
use serde_json::{Value, json};

use crate::binding::WindowBinding;

use super::refs::{LiveRefs, StoredCapture, StoredMark};

pub(super) struct CaptureDelivery {
    pub capture_id: String,
    pub window_id: u64,
    pub origin_logical: [f64; 2],
    pub scale_120: u32,
    pub width: u32,
    pub height: u32,
    pub frame_seq: u64,
    pub structural_revision: u64,
    pub png: Vec<u8>,
    pub marks: Vec<StoredMark>,
    pub mode: Delivery,
    pub extra: Value,
}

pub(super) fn generate_grant_token() -> Option<NonZeroU64> {
    let mut bytes = [0u8; 8];
    File::open("/dev/urandom")
        .and_then(|mut urandom| urandom.read_exact(&mut bytes))
        .ok()?;
    let raw = u64::from_ne_bytes(bytes);
    NonZeroU64::new(raw.max(1))
}

pub(super) fn mark_center_logical(capture: &StoredCapture, bounds_px: [u32; 4]) -> [f64; 2] {
    let [x, y, w, h] = bounds_px;
    let cx_px = f64::from(x) + f64::from(w) / 2.0;
    let cy_px = f64::from(y) + f64::from(h) / 2.0;
    let factor = 120.0 / f64::from(capture.scale_120.max(1));
    [
        capture.origin_logical[0] + cx_px * factor,
        capture.origin_logical[1] + cy_px * factor,
    ]
}

pub(super) fn unavailable_window_json(token: &str, app_id: &str, title: &str) -> Value {
    json!({
        "ref": token,
        "app_id": app_id,
        "title": title,
        "status": "unavailable",
        "coverage": "unreachable",
        "controls": [],
    })
}

pub(super) fn empty_binding_json(
    token: &str,
    app_id: &str,
    title: &str,
    binding: &WindowBinding,
) -> Value {
    let mut value = json!({
        "ref": token,
        "app_id": app_id,
        "title": title,
        "status": "unavailable",
        "coverage": binding.readiness.coverage,
        "controls": [],
    });
    if let Some(remedy) = binding.remedy {
        value["remedy"] = json!(remedy);
    }
    value
}

pub(super) fn format_bound_controls(
    refs: &LiveRefs,
    control_refs: Vec<String>,
    limit: usize,
) -> Vec<Value> {
    control_refs
        .into_iter()
        .take(limit)
        .filter_map(|cref| {
            let entry = refs.resolve_control(&cref)?;
            let mut value = json!({
                "ref": cref,
                "role": entry.role,
                "bounds_logical": entry.bounds_logical,
            });
            if let Some(name) = &entry.name {
                value["name"] = json!(name);
            }
            Some(value)
        })
        .collect()
}

pub(super) fn control_matches_selector(item: &Value, wanted_role: &str, wanted_name: &str) -> bool {
    let role_ok = item["role"]
        .as_str()
        .is_some_and(|r| r.to_ascii_lowercase() == wanted_role);
    let name_ok = item["name"]
        .as_str()
        .is_some_and(|n| n.to_ascii_lowercase().contains(wanted_name));
    role_ok && name_ok
}

pub(super) fn authorize_capture(
    revoked: bool,
    deadline: Instant,
    has_capture: bool,
) -> Result<(), ErrorCode> {
    if revoked || Instant::now() >= deadline {
        return Err(ErrorCode::Revoked);
    }
    if has_capture {
        Ok(())
    } else {
        Err(ErrorCode::Denied)
    }
}

pub(super) fn build_capture_meta(delivery: &CaptureDelivery) -> Value {
    let mut value = json!({
        "capture": delivery.capture_id,
        "width": delivery.width,
        "height": delivery.height,
        "frame_seq": delivery.frame_seq,
        "structural_revision": delivery.structural_revision,
    });
    if !delivery.marks.is_empty() {
        let marks: Vec<Value> = delivery
            .marks
            .iter()
            .map(|m| mark_to_json(m, delivery.structural_revision))
            .collect();
        value["control_map"] = json!({
            "capture": delivery.capture_id,
            "marks": marks,
        });
    }
    if let (Some(dst), Some(src)) = (value.as_object_mut(), delivery.extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    value
}

fn mark_to_json(mark: &StoredMark, revision: u64) -> Value {
    json!({
        "mark": mark.mark.get(),
        "tag_bounds_px": mark.tag_bounds_px,
        "ref": mark.control_ref,
        "revision": revision,
        "role": mark.role,
        "name": mark.name,
        "name_status": mark.name_status,
        "states": [],
        "actions": [],
        "scroll_parent": null,
        "bounds_logical": mark.bounds_logical,
        "bounds_px": mark.bounds_px,
    })
}

pub(super) fn attach_image_descriptor(mut value: Value, image: ImageDescriptor) -> Value {
    value["image"] = json!(image);
    value
}

pub(super) fn create_private_export_dir() -> Option<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("kylver-exports-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .ok()
}
