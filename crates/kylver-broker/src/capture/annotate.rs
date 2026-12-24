// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;

use kylver_protocol::automation::command::{Mode, Strategy};
use kylver_protocol::automation::{ControlState, ErrorCode, NameStatus};

use super::auth::CapturedFrame;
use super::tags::{BarEdge, Layout, Tag, outline};
use super::{Rect, RgbaFrame};

#[cfg(test)]
mod tests;

pub const MAX_MARKS_LIMIT: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub struct MarkCandidate {
    pub id: u32,
    pub role: String,
    pub name: Option<String>,
    pub name_status: NameStatus,
    pub states: Vec<ControlState>,
    pub actions: Vec<String>,
    pub bounds_logical: [f64; 4],
    pub visible: bool,
    pub enabled: bool,
    pub interactive: bool,
    pub key: Option<String>,
    pub parent: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkBinding {
    pub capture_id: String,
    pub surface_generation: u64,
    pub structural_revision: u64,
    pub semantic_revision: u64,
    pub frame_seq: u64,
}

impl MarkBinding {
    pub fn from_capture(capture: &CapturedFrame) -> Self {
        Self {
            capture_id: capture.capture_id.clone(),
            surface_generation: capture.identity.generation,
            structural_revision: capture.identity.structural_revision,
            semantic_revision: capture.identity.semantic_revision,
            frame_seq: capture.identity.frame_seq,
        }
    }

    pub fn matches_state(&self, current: &Self) -> bool {
        self.surface_generation == current.surface_generation
            && self.structural_revision == current.structural_revision
            && self.semantic_revision == current.semantic_revision
            && self.frame_seq == current.frame_seq
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmittedMark {
    pub mark: NonZeroU32,
    pub candidate_id: u32,
    pub role: String,
    pub name: Option<String>,
    pub name_status: NameStatus,
    pub bounds_px: Rect,
    pub tag_bounds_px: Option<Rect>,
    pub leader_bounds_px: Option<Rect>,
    pub binding: MarkBinding,
}

#[derive(Clone, Debug)]
pub struct MarkQuery<'a> {
    pub capture_id: &'a str,
    pub mark: NonZeroU32,
    pub current: &'a MarkBinding,
    pub current_bounds_px: Option<Rect>,
}

#[derive(Clone, Debug)]
pub struct AnnotationRequest {
    pub mode: Mode,
    pub strategy: Strategy,
    pub cursor: usize,
    pub limit: usize,
    pub bar_edge: Option<BarEdge>,
    pub draw_labels: bool,
    pub role_filter: Option<String>,
    pub action_filter: Option<String>,
}

impl Default for AnnotationRequest {
    fn default() -> Self {
        Self {
            mode: Mode::Interactive,
            strategy: Strategy::Deterministic,
            cursor: 0,
            limit: 32,
            bar_edge: None,
            draw_labels: true,
            role_filter: None,
            action_filter: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AnnotatedCapture {
    pub binding: MarkBinding,
    pub content_size_px: [u32; 2],
    pub rendered_size_px: [u32; 2],
    pub png: Vec<u8>,
    pub frame: RgbaFrame,
    pub marks: Vec<EmittedMark>,
    pub next_cursor: Option<usize>,
    pub total_candidates: usize,
    pub unplaced_count: usize,
}

#[derive(Clone, Debug)]
pub struct ProjectedCandidate<'a> {
    pub candidate: &'a MarkCandidate,
    pub bounds_px: Rect,
}

struct StoredCapture {
    surface: String,
    binding: MarkBinding,
    marks: Vec<EmittedMark>,
}

#[derive(Default)]
pub struct MarkStore {
    captures: HashMap<String, StoredCapture>,
    active_by_surface: HashMap<String, String>,
}

impl MarkStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, surface: &str, capture: &AnnotatedCapture) {
        let capture_id = capture.binding.capture_id.clone();
        self.captures.retain(|_, entry| entry.surface != surface);
        self.active_by_surface
            .insert(surface.to_owned(), capture_id.clone());
        self.captures.insert(
            capture_id,
            StoredCapture {
                surface: surface.to_owned(),
                binding: capture.binding.clone(),
                marks: capture.marks.clone(),
            },
        );
    }

    pub fn invalidate_surface(&mut self, surface: &str) {
        self.active_by_surface.remove(surface);
        self.captures.retain(|_, entry| entry.surface != surface);
    }

    pub fn active_capture(&self, surface: &str) -> Option<&str> {
        self.active_by_surface.get(surface).map(String::as_str)
    }

    pub fn lookup(&self, query: &MarkQuery<'_>) -> Result<&EmittedMark, ErrorCode> {
        let stored = self
            .captures
            .get(query.capture_id)
            .ok_or(ErrorCode::StaleCapture)?;
        let active = self
            .active_by_surface
            .get(&stored.surface)
            .map(String::as_str);
        if active != Some(query.capture_id) {
            return Err(ErrorCode::StaleCapture);
        }
        if !stored.binding.matches_state(query.current) {
            return Err(ErrorCode::StaleTarget);
        }
        let emitted = stored
            .marks
            .iter()
            .find(|entry| entry.mark == query.mark)
            .ok_or(ErrorCode::StaleTarget)?;
        if query
            .current_bounds_px
            .is_some_and(|bounds| bounds != emitted.bounds_px)
        {
            return Err(ErrorCode::StaleTarget);
        }
        Ok(emitted)
    }
}

pub fn project_candidates<'a>(
    capture: &CapturedFrame,
    candidates: &'a [MarkCandidate],
) -> Vec<ProjectedCandidate<'a>> {
    let crop_offset = capture.crop_offset_px;
    let canvas_size = capture.size_px();
    let mut projected = Vec::new();
    for candidate in candidates {
        let Ok(surface_rect) = capture
            .geometry
            .project_logical_rect(candidate.bounds_logical)
        else {
            continue;
        };
        if let Some(bounds_px) = clip_to_crop(surface_rect, crop_offset, canvas_size) {
            projected.push(ProjectedCandidate {
                candidate,
                bounds_px,
            });
        }
    }
    projected
}

fn clip_to_crop([x, y, w, h]: Rect, [off_x, off_y]: [u32; 2], [cw, ch]: [u32; 2]) -> Option<Rect> {
    let r = x.checked_add(w)?;
    let b = y.checked_add(h)?;
    let crop_r = off_x.checked_add(cw)?;
    let crop_b = off_y.checked_add(ch)?;
    let ix0 = x.max(off_x);
    let iy0 = y.max(off_y);
    let ix1 = r.min(crop_r);
    let iy1 = b.min(crop_b);
    if ix1 <= ix0 || iy1 <= iy0 {
        return None;
    }
    Some([ix0 - off_x, iy0 - off_y, ix1 - ix0, iy1 - iy0])
}

pub fn matches_mode(candidate: &MarkCandidate, request: &AnnotationRequest) -> bool {
    let mode_ok = match request.mode {
        Mode::Interactive => candidate.visible && candidate.interactive,
        Mode::Accessibility => {
            candidate.visible && (candidate.interactive || !candidate.role.is_empty())
        }
        _ => false,
    };
    if !mode_ok {
        return false;
    }
    let role_ok = request
        .role_filter
        .as_deref()
        .is_none_or(|role| candidate.role == role);
    let action_ok = request
        .action_filter
        .as_deref()
        .is_none_or(|action| candidate.actions.iter().any(|a| a == action));
    role_ok && action_ok
}

pub fn rank_deterministic_ids(projected: &[ProjectedCandidate<'_>]) -> Vec<u32> {
    let mut indices: Vec<usize> = (0..projected.len()).collect();
    indices.sort_by_key(|&idx| {
        let entry = &projected[idx];
        let [x, y, w, h] = entry.bounds_px;
        (
            !entry.candidate.visible,
            !entry.candidate.enabled,
            !entry.candidate.interactive,
            y,
            x,
            w,
            h,
            entry.candidate.id,
        )
    });
    indices
        .into_iter()
        .map(|i| projected[i].candidate.id)
        .collect()
}

pub fn select_candidate_ids(
    projected: &[ProjectedCandidate<'_>],
    request: &AnnotationRequest,
) -> (Vec<u32>, Option<usize>) {
    let limit = request.limit.clamp(1, MAX_MARKS_LIMIT);
    match request.strategy {
        Strategy::Raw => {
            let start = request.cursor.min(projected.len());
            let end = start.saturating_add(limit).min(projected.len());
            let ids = projected[start..end]
                .iter()
                .map(|entry| entry.candidate.id)
                .collect();
            let next_cursor = (end < projected.len()).then_some(end);
            (ids, next_cursor)
        }
        Strategy::Deterministic | Strategy::Adaptive => {
            let ranked = rank_deterministic_ids(projected);
            let ids = ranked.into_iter().take(limit).collect();
            (ids, None)
        }
    }
}

pub fn annotate_capture(
    capture: &CapturedFrame,
    candidates: &[MarkCandidate],
    request: &AnnotationRequest,
) -> Result<AnnotatedCapture, ErrorCode> {
    annotate_inner(capture, candidates, request, None)
}

pub fn annotate_with_order(
    capture: &CapturedFrame,
    candidates: &[MarkCandidate],
    request: &AnnotationRequest,
    ordered_ids: &[u32],
) -> Result<AnnotatedCapture, ErrorCode> {
    annotate_inner(capture, candidates, request, Some(ordered_ids))
}

fn annotate_inner(
    capture: &CapturedFrame,
    candidates: &[MarkCandidate],
    request: &AnnotationRequest,
    explicit_order: Option<&[u32]>,
) -> Result<AnnotatedCapture, ErrorCode> {
    validate_request(request)?;
    if has_duplicate_id(candidates.iter().map(|c| c.id)) {
        return Err(ErrorCode::InvalidArgument);
    }
    let all_projected = project_candidates(capture, candidates);
    let projected: Vec<_> = all_projected
        .iter()
        .filter(|entry| matches_mode(entry.candidate, request))
        .cloned()
        .collect();
    let total_candidates = projected.len();
    let (selected_ids, next_cursor) = match explicit_order {
        Some(order) => {
            if has_duplicate_id(order.iter().copied()) {
                return Err(ErrorCode::InvalidArgument);
            }
            let limit = request.limit.clamp(1, MAX_MARKS_LIMIT);
            (order.iter().copied().take(limit).collect(), None)
        }
        None => select_candidate_ids(&projected, request),
    };
    let plan = RenderPlan {
        reserve: &all_projected,
        projected: &projected,
        selected_ids: &selected_ids,
        request,
        next_cursor,
        total_candidates,
    };
    render_selected(capture, &plan)
}

struct RenderPlan<'a> {
    reserve: &'a [ProjectedCandidate<'a>],
    projected: &'a [ProjectedCandidate<'a>],
    selected_ids: &'a [u32],
    request: &'a AnnotationRequest,
    next_cursor: Option<usize>,
    total_candidates: usize,
}

struct PlacementInputs<'a> {
    by_id: &'a HashMap<u32, &'a ProjectedCandidate<'a>>,
    selected_ids: &'a [u32],
    draw_labels: bool,
    binding: &'a MarkBinding,
}

fn validate_request(request: &AnnotationRequest) -> Result<(), ErrorCode> {
    if !matches!(request.mode, Mode::Interactive | Mode::Accessibility) {
        return Err(ErrorCode::Unsupported);
    }
    if !(1..=MAX_MARKS_LIMIT).contains(&request.limit) {
        return Err(ErrorCode::InvalidArgument);
    }
    if request.strategy != Strategy::Raw && request.cursor != 0 {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

struct PlacedMarks {
    marks: Vec<EmittedMark>,
    drawn_tags: Vec<(Rect, Tag)>,
    unplaced_count: usize,
}

fn render_selected(
    capture: &CapturedFrame,
    plan: &RenderPlan<'_>,
) -> Result<AnnotatedCapture, ErrorCode> {
    let mut canvas = capture.native_frame.clone();
    let content_size_px = canvas.size_px();
    let mut layout = Layout::new(content_size_px, plan.request.bar_edge);
    for entry in plan.reserve {
        if entry.candidate.visible {
            layout.reserve(entry.bounds_px, entry.candidate.key.as_deref());
        }
    }
    let binding = MarkBinding::from_capture(capture);
    let by_id: HashMap<u32, &ProjectedCandidate<'_>> =
        plan.projected.iter().map(|p| (p.candidate.id, p)).collect();
    let inputs = PlacementInputs {
        by_id: &by_id,
        selected_ids: plan.selected_ids,
        draw_labels: plan.request.draw_labels,
        binding: &binding,
    };
    let placed = place_marks(&mut layout, &inputs)?;

    if layout.rendered_size() != content_size_px && !layout.extend(&mut canvas) {
        return Err(ErrorCode::Internal);
    }
    let rendered_size_px = canvas.size_px();
    if rendered_size_px != layout.rendered_size() {
        return Err(ErrorCode::Internal);
    }
    for (target_bounds, tag) in placed.drawn_tags {
        outline(&mut canvas, target_bounds);
        tag.draw(&mut canvas);
    }
    let png = canvas.encode_png()?;
    Ok(AnnotatedCapture {
        binding,
        content_size_px,
        rendered_size_px,
        png,
        frame: canvas,
        marks: placed.marks,
        next_cursor: plan.next_cursor,
        total_candidates: plan.total_candidates,
        unplaced_count: placed.unplaced_count,
    })
}

fn has_duplicate_id(ids: impl IntoIterator<Item = u32>) -> bool {
    let mut iter = ids.into_iter();
    let mut seen = HashSet::with_capacity(iter.size_hint().0);
    iter.any(|id| !seen.insert(id))
}

fn place_tag(
    layout: &mut Layout,
    bounds_px: Rect,
    mark_num: NonZeroU32,
    draw_labels: bool,
) -> (Option<Rect>, Option<Rect>, Option<(Rect, Tag)>) {
    if !draw_labels {
        return (None, None, None);
    }
    match layout.place(bounds_px, mark_num.get() as usize) {
        Some(tag) => (Some(tag.bounds), Some(tag.leader), Some((bounds_px, tag))),
        None => (None, None, None),
    }
}

fn place_marks(
    layout: &mut Layout,
    inputs: &PlacementInputs<'_>,
) -> Result<PlacedMarks, ErrorCode> {
    let mut marks = Vec::with_capacity(inputs.selected_ids.len());
    let mut seen = HashSet::with_capacity(inputs.selected_ids.len());
    let mut drawn_tags = Vec::new();
    let mut unplaced_count = 0usize;
    for (index, &candidate_id) in inputs.selected_ids.iter().enumerate() {
        if !seen.insert(candidate_id) {
            return Err(ErrorCode::InvalidArgument);
        }
        let Some(&entry) = inputs.by_id.get(&candidate_id) else {
            return Err(ErrorCode::InvalidArgument);
        };
        let mark_num = u32::try_from(index + 1)
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or(ErrorCode::Unavailable)?;
        let (tag_bounds_px, leader_bounds_px, drawn) =
            place_tag(layout, entry.bounds_px, mark_num, inputs.draw_labels);
        if let Some(item) = drawn {
            drawn_tags.push(item);
        } else if inputs.draw_labels {
            unplaced_count += 1;
        }
        marks.push(EmittedMark {
            mark: mark_num,
            candidate_id,
            role: entry.candidate.role.clone(),
            name: entry.candidate.name.clone(),
            name_status: entry.candidate.name_status,
            bounds_px: entry.bounds_px,
            tag_bounds_px,
            leader_bounds_px,
            binding: inputs.binding.clone(),
        });
    }
    Ok(PlacedMarks {
        marks,
        drawn_tags,
        unplaced_count,
    })
}
