// SPDX-License-Identifier: MIT

use kylver_protocol::automation::command::{Annotation, Mode};
use kylver_protocol::automation::{ErrorCode, NameStatus};

use crate::binding::BoundControl;
use crate::capture::annotate::{AnnotationRequest, MarkCandidate, annotate_capture};
use crate::capture::auth::CapturedFrame;
use crate::capture::{FrameIdentity, Rect, RgbaFrame, SurfaceGeometry};

use super::atspi::is_password_role;
use super::refs::StoredMark;

pub struct AnnotateOutcome {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub marks: Vec<StoredMark>,
}

const MAX_PNG_DIM: u32 = 8192;
const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;

fn valid_png_dimensions(width: u32, height: u32) -> bool {
    let within_width = width > 0 && width <= MAX_PNG_DIM;
    let within_height = height > 0 && height <= MAX_PNG_DIM;
    within_width && within_height
}

pub fn decode_png(bytes: &[u8]) -> Result<RgbaFrame, ErrorCode> {
    let limits = png::Limits {
        bytes: MAX_DECODED_BYTES,
    };
    let decoder = png::Decoder::new_with_limits(std::io::Cursor::new(bytes), limits);
    let mut reader = decoder
        .read_info()
        .map_err(|_| ErrorCode::InvalidArgument)?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    if !valid_png_dimensions(width, height) {
        return Err(ErrorCode::ImageTooLarge);
    }
    let rgba_bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(ErrorCode::ImageTooLarge)?;
    if rgba_bytes > MAX_DECODED_BYTES {
        return Err(ErrorCode::ImageTooLarge);
    }
    let out_size = reader
        .output_buffer_size()
        .ok_or(ErrorCode::ImageTooLarge)?;
    if out_size > MAX_DECODED_BYTES {
        return Err(ErrorCode::ImageTooLarge);
    }
    let mut buf = vec![0u8; out_size];
    let frame_info = reader
        .next_frame(&mut buf)
        .map_err(|_| ErrorCode::Internal)?;
    let raw = &buf[..frame_info.buffer_size()];
    let rgba = match frame_info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => rgb_to_rgba(raw),
        _ => return Err(ErrorCode::Unsupported),
    };
    RgbaFrame::new(width, height, rgba)
}

fn crop_bounds(region: Rect, size: [u32; 2]) -> Result<(u32, u32), ErrorCode> {
    let [x, y, w, h] = region;
    if w == 0 || h == 0 {
        return Err(ErrorCode::InvalidArgument);
    }
    let right = x.checked_add(w).ok_or(ErrorCode::InvalidArgument)?;
    let bottom = y.checked_add(h).ok_or(ErrorCode::InvalidArgument)?;
    if right > size[0] || bottom > size[1] {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok((right, bottom))
}

pub fn crop_png(png_bytes: &[u8], region: Rect) -> Result<(Vec<u8>, u32, u32), ErrorCode> {
    let frame = decode_png(png_bytes)?;
    let [x, y, w, h] = region;
    let (right, bottom) = crop_bounds(region, frame.size_px())?;
    let mut pixels = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for row in y..bottom {
        for col in x..right {
            pixels.extend_from_slice(&frame.get_pixel(col, row));
        }
    }
    let cropped = RgbaFrame::new(w, h, pixels)?;
    Ok((cropped.encode_png()?, w, h))
}

pub struct AnnotateInput<'a> {
    pub capture_id: &'a str,
    pub frame_seq: u64,
    pub structural_revision: u64,
    pub png_bytes: Vec<u8>,
    pub size: [u32; 2],
    pub origin_logical: [f64; 2],
    pub scale_120: u32,
    pub transform: u8,
    pub crop_offset_px: [u32; 2],
    pub annotation: Option<&'a Annotation>,
    pub controls: &'a [BoundControl],
    pub control_refs: &'a [String],
}

pub fn maybe_annotate(input: AnnotateInput<'_>) -> Result<AnnotateOutcome, ErrorCode> {
    let Some(annotation) = input.annotation else {
        return Ok(AnnotateOutcome {
            png: input.png_bytes,
            width: input.size[0],
            height: input.size[1],
            marks: Vec::new(),
        });
    };
    if !matches!(annotation.mode, Mode::Interactive | Mode::Accessibility) {
        return Err(ErrorCode::Unsupported);
    }
    let captured = build_captured_frame(&input)?;
    let candidates = build_mark_candidates(input.controls, input.origin_logical);
    let req = annotation_request(annotation);
    let annotated = annotate_capture(&captured, &candidates, &req)?;
    let marks = annotated
        .marks
        .into_iter()
        .map(|mark| to_stored_mark(mark, input.controls, input.control_refs))
        .collect();
    Ok(AnnotateOutcome {
        png: annotated.png,
        width: annotated.rendered_size_px[0],
        height: annotated.rendered_size_px[1],
        marks,
    })
}

fn to_stored_mark(
    mark: crate::capture::annotate::EmittedMark,
    controls: &[BoundControl],
    control_refs: &[String],
) -> StoredMark {
    let idx = mark.candidate_id.saturating_sub(1) as usize;
    let bounds_logical = controls.get(idx).map_or([0.0; 4], |c| c.bounds_logical);
    let control_ref = control_refs
        .get(idx)
        .cloned()
        .or_else(|| controls.get(idx).map(|c| c.object_path.clone()))
        .unwrap_or_default();
    StoredMark {
        mark: mark.mark,
        control_ref,
        bounds_px: mark.bounds_px,
        tag_bounds_px: mark.tag_bounds_px,
        bounds_logical,
        role: mark.role,
        name: mark.name,
        name_status: mark.name_status,
    }
}

fn unrotated_logical_size(displayed: [u32; 2], scale_120: u32, transform: u8) -> [u32; 2] {
    let (unrot_w, unrot_h) = match transform {
        1 | 3 => (displayed[1], displayed[0]),
        _ => (displayed[0], displayed[1]),
    };
    let scale = u64::from(scale_120);
    let to_logical = |px: u32| ((u64::from(px) * 120 + scale / 2) / scale).max(1) as u32;
    [to_logical(unrot_w), to_logical(unrot_h)]
}

fn build_captured_frame(input: &AnnotateInput<'_>) -> Result<CapturedFrame, ErrorCode> {
    let frame = decode_png(&input.png_bytes)?;
    let scale_120 = input.scale_120.max(1);
    let transform = if input.transform <= 3 {
        input.transform
    } else {
        0
    };
    let full_w = frame.width().saturating_add(input.crop_offset_px[0]);
    let full_h = frame.height().saturating_add(input.crop_offset_px[1]);
    let size_logical = unrotated_logical_size([full_w, full_h], scale_120, transform);
    Ok(CapturedFrame {
        capture_id: input.capture_id.to_owned(),
        surface: String::new(),
        parent: None,
        identity: FrameIdentity {
            wl_surface_id: 1,
            generation: 1,
            frame_seq: input.frame_seq,
            structural_revision: input.structural_revision,
            semantic_revision: input.structural_revision,
        },
        geometry: SurfaceGeometry {
            origin_logical: [0.0, 0.0],
            size_logical,
            scale_120,
            transform,
        },
        surface_origin_px: [0, 0],
        crop_offset_px: input.crop_offset_px,
        native_frame: frame,
        png: input.png_bytes.clone(),
    })
}

fn build_mark_candidates(
    controls: &[BoundControl],
    origin_logical: [f64; 2],
) -> Vec<MarkCandidate> {
    controls
        .iter()
        .enumerate()
        .map(|(idx, control)| {
            let name_status = if control.name.is_some() {
                NameStatus::Ok
            } else if is_password_role(&control.role) {
                NameStatus::Redacted
            } else {
                NameStatus::Missing
            };
            let [x, y, w, h] = control.bounds_logical;
            MarkCandidate {
                id: (idx + 1) as u32,
                role: control.role.clone(),
                name: control.name.clone(),
                name_status,
                states: Vec::new(),
                actions: Vec::new(),
                bounds_logical: [x - origin_logical[0], y - origin_logical[1], w, h],
                visible: true,
                enabled: true,
                interactive: true,
                key: Some(control.object_path.clone()),
                parent: None,
            }
        })
        .collect()
}

fn annotation_request(annotation: &Annotation) -> AnnotationRequest {
    AnnotationRequest {
        mode: annotation.mode,
        strategy: annotation.strategy,
        cursor: annotation.offset.unwrap_or(0),
        limit: annotation.max_marks.unwrap_or(32),
        bar_edge: None,
        draw_labels: annotation.labels.unwrap_or(true),
        role_filter: annotation.role.clone(),
        action_filter: annotation.action.clone(),
    }
}

fn rgb_to_rgba(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((raw.len() / 3) * 4);
    for chunk in raw.as_chunks::<3>().0 {
        out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
    }
    out
}
