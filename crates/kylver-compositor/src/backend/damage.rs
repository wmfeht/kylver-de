// SPDX-License-Identifier: MIT

mod scene;

use std::collections::{HashMap, VecDeque};

use kylver_core::Rect;
use kylver_gpu::{OutputTransform, PhysicalRect, logical_rect_to_physical_transformed};

pub const MAX_DAMAGE_HISTORY: usize = 8;

pub const MAX_DAMAGE_CLIPS: usize = 16;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DrmModeRect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

impl DrmModeRect {
    #[must_use]
    pub fn from_physical_rect(rect: PhysicalRect) -> Option<Self> {
        if rect.is_empty() {
            return None;
        }
        let x1 = i32::try_from(rect.x).ok()?;
        let y1 = i32::try_from(rect.y).ok()?;
        let x2 = i32::try_from(rect.right()).ok()?;
        let y2 = i32::try_from(rect.bottom()).ok()?;
        (x2 > x1 && y2 > y1).then_some(Self { x1, y1, x2, y2 })
    }

    #[must_use]
    pub fn to_ne_bytes(self) -> [u8; 16] {
        let mut out = [0_u8; 16];
        out[0..4].copy_from_slice(&self.x1.to_ne_bytes());
        out[4..8].copy_from_slice(&self.y1.to_ne_bytes());
        out[8..12].copy_from_slice(&self.x2.to_ne_bytes());
        out[12..16].copy_from_slice(&self.y2.to_ne_bytes());
        out
    }
}

#[must_use]
pub fn drm_mode_rects_from_physical(rects: &[PhysicalRect]) -> Vec<DrmModeRect> {
    rects
        .iter()
        .filter_map(|&r| DrmModeRect::from_physical_rect(r))
        .collect()
}

#[must_use]
pub fn encode_drm_mode_rects(rects: &[PhysicalRect]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(rects.len().saturating_mul(16));
    for rect in rects {
        if let Some(mode_rect) = DrmModeRect::from_physical_rect(*rect) {
            bytes.extend_from_slice(&mode_rect.to_ne_bytes());
        }
    }
    bytes
}

#[must_use]
pub fn project_logical_rect_to_physical(
    rect: Rect,
    logical_size: [f32; 2],
    phys_size: (u32, u32),
    output_scale: f32,
    transform: OutputTransform,
    expand_px: u32,
) -> Option<PhysicalRect> {
    if empty_size(phys_size) {
        return None;
    }
    let phys = logical_rect_to_physical_transformed(
        rect,
        logical_size,
        phys_size,
        output_scale,
        transform,
    );
    if !phys.x.is_finite() || !phys.y.is_finite() {
        return None;
    }
    if !valid_extent(phys) {
        return None;
    }
    let base = clipped_pixels(phys, phys_size)?;
    if expand_px > 0 {
        base.inflate(expand_px, phys_size.0, phys_size.1)
    } else {
        Some(base)
    }
}

#[must_use]
pub fn project_logical_rect_to_physical_inward(
    rect: Rect,
    geom: ([f32; 2], (u32, u32), f32, OutputTransform),
    inset_px: u32,
) -> Option<PhysicalRect> {
    let (logical_size, phys_size, output_scale, transform) = geom;
    if empty_size(phys_size) {
        return None;
    }
    let phys = logical_rect_to_physical_transformed(
        rect,
        logical_size,
        phys_size,
        output_scale,
        transform,
    );
    if !phys.x.is_finite() || !phys.y.is_finite() {
        return None;
    }
    if !valid_extent(phys) {
        return None;
    }
    clipped_pixels_inward(phys, phys_size, inset_px)
}

fn clipped_pixels_inward(phys: Rect, phys_size: (u32, u32), inset_px: u32) -> Option<PhysicalRect> {
    let pw = phys_size.0 as f32;
    let ph = phys_size.1 as f32;
    let inset = inset_px as f32;
    let x0_f = phys.x.ceil() + inset;
    let y0_f = phys.y.ceil() + inset;
    let x1_f = (phys.x + phys.width).floor() - inset;
    let y1_f = (phys.y + phys.height).floor() - inset;
    if x1_f <= x0_f || y1_f <= y0_f {
        return None;
    }
    if x1_f <= 0.0 || y1_f <= 0.0 {
        return None;
    }
    if x0_f >= pw || y0_f >= ph {
        return None;
    }
    let x0 = x0_f.clamp(0.0, pw) as u32;
    let y0 = y0_f.clamp(0.0, ph) as u32;
    let x1 = x1_f.clamp(0.0, pw) as u32;
    let y1 = y1_f.clamp(0.0, ph) as u32;
    (x1 > x0 && y1 > y0).then(|| PhysicalRect::new(x0, y0, x1 - x0, y1 - y0))
}

#[must_use]
pub fn subtract_rect(target: PhysicalRect, cut: PhysicalRect) -> Vec<PhysicalRect> {
    if target.is_empty() {
        return Vec::new();
    }
    let Some(inter) = target.intersect(cut) else {
        return vec![target];
    };
    if inter == target {
        return Vec::new();
    }
    let mut strips = Vec::with_capacity(4);
    if inter.y > target.y {
        strips.push(PhysicalRect::new(
            target.x,
            target.y,
            target.width,
            inter.y - target.y,
        ));
    }
    if inter.bottom() < target.bottom() {
        strips.push(PhysicalRect::new(
            target.x,
            inter.bottom(),
            target.width,
            target.bottom() - inter.bottom(),
        ));
    }
    if inter.x > target.x {
        strips.push(PhysicalRect::new(
            target.x,
            inter.y,
            inter.x - target.x,
            inter.height,
        ));
    }
    if inter.right() < target.right() {
        strips.push(PhysicalRect::new(
            inter.right(),
            inter.y,
            target.right() - inter.right(),
            inter.height,
        ));
    }
    strips
}

fn valid_extent(rect: Rect) -> bool {
    rect.width.is_finite() && rect.height.is_finite() && rect.width > 0.0 && rect.height > 0.0
}

fn clipped_pixels(phys: Rect, phys_size: (u32, u32)) -> Option<PhysicalRect> {
    let pw = phys_size.0 as f32;
    let ph = phys_size.1 as f32;
    let x0_f = phys.x.floor();
    let y0_f = phys.y.floor();
    let x1_f = (phys.x + phys.width).ceil();
    let y1_f = (phys.y + phys.height).ceil();

    if x1_f <= 0.0 || y1_f <= 0.0 {
        return None;
    }
    if x0_f >= pw || y0_f >= ph {
        return None;
    }

    let x0 = x0_f.clamp(0.0, pw) as u32;
    let y0 = y0_f.clamp(0.0, ph) as u32;
    let x1 = x1_f.clamp(0.0, pw) as u32;
    let y1 = y1_f.clamp(0.0, ph) as u32;
    let w = x1.saturating_sub(x0);
    let h = y1.saturating_sub(y0);
    if w == 0 || h == 0 {
        return None;
    }
    Some(PhysicalRect::new(x0, y0, w, h))
}

#[must_use]
pub fn project_buffer_damage_to_logical(
    damage_rect: (u32, u32, u32, u32),
    buffer_size: (u32, u32),
    src_uv: Rect,
    buffer_transform: OutputTransform,
    dst_rect: Rect,
) -> Option<Rect> {
    let (bx, by, bw, bh) = damage_rect;
    let (buf_w, buf_h) = buffer_size;
    if empty_size((bw, bh)) || empty_size(buffer_size) {
        return None;
    }
    if !valid_extent(dst_rect) || !valid_extent(src_uv) {
        return None;
    }

    let bw_f = buf_w as f32;
    let bh_f = buf_h as f32;
    let nx0 = (bx as f32 / bw_f).clamp(0.0, 1.0);
    let ny0 = (by as f32 / bh_f).clamp(0.0, 1.0);
    let nx1 = (bx.saturating_add(bw) as f32 / bw_f).clamp(0.0, 1.0);
    let ny1 = (by.saturating_add(bh) as f32 / bh_f).clamp(0.0, 1.0);
    if nx1 <= nx0 || ny1 <= ny0 {
        return None;
    }

    let uv = surface_uv(buffer_transform, (nx0, nx1), (ny0, ny1));
    crop_to_viewport(uv, src_uv, dst_rect)
}

fn empty_size((w, h): (u32, u32)) -> bool {
    w == 0 || h == 0
}

// Wayland's counter-clockwise transform from normalized buffer to surface UV coordinates.
fn surface_uv(
    buffer_transform: OutputTransform,
    (nx0, nx1): (f32, f32),
    (ny0, ny1): (f32, f32),
) -> (f32, f32, f32, f32) {
    match buffer_transform {
        OutputTransform::Normal => (nx0, nx1, ny0, ny1),
        OutputTransform::Rotate90 => (ny0, ny1, 1.0 - nx1, 1.0 - nx0),
        OutputTransform::Rotate180 => (1.0 - nx1, 1.0 - nx0, 1.0 - ny1, 1.0 - ny0),
        OutputTransform::Rotate270 => (1.0 - ny1, 1.0 - ny0, nx0, nx1),
        OutputTransform::Flipped => (1.0 - nx1, 1.0 - nx0, ny0, ny1),
        OutputTransform::Flipped90 => (ny0, ny1, nx0, nx1),
        OutputTransform::Flipped180 => (nx0, nx1, 1.0 - ny1, 1.0 - ny0),
        OutputTransform::Flipped270 => (1.0 - ny1, 1.0 - ny0, 1.0 - nx1, 1.0 - nx0),
    }
}

fn crop_to_viewport(
    (su0, su1, sv0, sv1): (f32, f32, f32, f32),
    src_uv: Rect,
    dst_rect: Rect,
) -> Option<Rect> {
    let uv_x0 = src_uv.x;
    let uv_y0 = src_uv.y;
    let uv_x1 = src_uv.x + src_uv.width;
    let uv_y1 = src_uv.y + src_uv.height;

    let ix0 = su0.max(uv_x0);
    let iy0 = sv0.max(uv_y0);
    let ix1 = su1.min(uv_x1);
    let iy1 = sv1.min(uv_y1);
    if ix1 <= ix0 || iy1 <= iy0 {
        return None;
    }

    let lx0 = dst_rect.x + ((ix0 - uv_x0) / src_uv.width) * dst_rect.width;
    let ly0 = dst_rect.y + ((iy0 - uv_y0) / src_uv.height) * dst_rect.height;
    let lx1 = dst_rect.x + ((ix1 - uv_x0) / src_uv.width) * dst_rect.width;
    let ly1 = dst_rect.y + ((iy1 - uv_y0) / src_uv.height) * dst_rect.height;
    let lw = lx1 - lx0;
    let lh = ly1 - ly0;
    (lw > 0.0 && lh > 0.0).then_some(Rect::new(lx0, ly0, lw, lh))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameDamage {
    Full,
    Rects(Vec<PhysicalRect>),
}

impl FrameDamage {
    #[must_use]
    pub const fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Rects(rects) if rects.is_empty())
    }

    #[must_use]
    pub fn as_rects(&self) -> Option<&[PhysicalRect]> {
        match self {
            Self::Full => None,
            Self::Rects(rects) => Some(rects.as_slice()),
        }
    }

    #[must_use]
    pub fn intersects(&self, rect: PhysicalRect) -> bool {
        if rect.is_empty() {
            return false;
        }
        match self {
            Self::Full => true,
            Self::Rects(rects) => rects.iter().any(|r| r.intersects(rect)),
        }
    }
}

#[must_use]
pub fn coalesce_damage_rects(
    rects: &[PhysicalRect],
    output_width: u32,
    output_height: u32,
    max_clips: usize,
) -> FrameDamage {
    if empty_size((output_width, output_height)) {
        return FrameDamage::Rects(Vec::new());
    }
    let cap = max_clips.max(1);
    let Some(mut work) = clipped_damage(rects, output_width, output_height) else {
        return FrameDamage::Full;
    };
    if work.is_empty() {
        return FrameDamage::Rects(Vec::new());
    }

    let size = (output_width, output_height);
    if coalesce_work(&mut work, size, cap) {
        return FrameDamage::Full;
    }

    // Deterministic canonical sort (top-to-bottom, left-to-right) for reproducible KMS blobs & tests.
    work.sort_by_key(|r| (r.y, r.x, r.width, r.height));
    if matches!(work.as_slice(), [only] if only.covers_output(output_width, output_height)) {
        FrameDamage::Full
    } else {
        FrameDamage::Rects(work)
    }
}

fn coalesce_work(work: &mut Vec<PhysicalRect>, size: (u32, u32), cap: usize) -> bool {
    absorb_zero_bloat_in_place(work, size)
        || split_overlaps_in_place(work, size, cap.saturating_mul(4))
        || merge_overlaps_in_place(work, size)
        || reduce_to_cap(work, size, cap)
}

fn try_absorb_zero_bloat_pair(
    rects: &mut Vec<PhysicalRect>,
    (i, j): (usize, usize),
    size: (u32, u32),
) -> OverlapStep {
    let (a, b) = (rects[i], rects[j]);
    if a.contains(b) {
        let _ = rects.swap_remove(j);
        return OverlapStep::Resolved;
    }
    if b.contains(a) {
        rects[i] = b;
        let _ = rects.swap_remove(j);
        return OverlapStep::Resolved;
    }
    if mergeable(a, b) && a.union(b).area() <= a.area().saturating_add(b.area()) {
        return if merge_pair(rects, (i, j), size) {
            OverlapStep::CoveredOutput
        } else {
            OverlapStep::Resolved
        };
    }
    OverlapStep::Unchanged
}

fn step_absorb_zero_bloat(rects: &mut Vec<PhysicalRect>, size: (u32, u32)) -> OverlapStep {
    for pair in pairs(rects.len()) {
        let step = try_absorb_zero_bloat_pair(rects, pair, size);
        if !matches!(step, OverlapStep::Unchanged) {
            return step;
        }
    }
    OverlapStep::Unchanged
}

fn absorb_zero_bloat_in_place(rects: &mut Vec<PhysicalRect>, size: (u32, u32)) -> bool {
    loop {
        match step_absorb_zero_bloat(rects, size) {
            OverlapStep::CoveredOutput => return true,
            OverlapStep::Resolved => {}
            OverlapStep::Unchanged => return false,
        }
    }
}

fn trim_overlaps_against_head(work: &mut Vec<PhysicalRect>) -> bool {
    let combined = work[0];
    let mut idx = 1;
    let mut has_untrimmed = false;
    while idx < work.len() {
        if !work[idx].intersects(combined) {
            idx += 1;
            continue;
        }
        let parts = subtract_rect(work[idx], combined);
        if parts.is_empty() {
            let _ = work.swap_remove(idx);
        } else if parts.len() == 1 {
            work[idx] = parts[0];
            idx += 1;
        } else {
            has_untrimmed = true;
            idx += 1;
        }
    }
    has_untrimmed
}

fn reduce_to_cap(work: &mut Vec<PhysicalRect>, size: (u32, u32), cap: usize) -> bool {
    while work.len() > cap {
        let pair = cheapest_pair(work);
        if merge_pair(work, pair, size) {
            return true;
        }
        work.swap(0, pair.0);
        if trim_overlaps_against_head(work) && merge_overlaps_in_place(work, size) {
            return true;
        }
    }
    false
}

fn clipped_damage(rects: &[PhysicalRect], w: u32, h: u32) -> Option<Vec<PhysicalRect>> {
    let mut work = Vec::with_capacity(rects.len());
    for rect in rects.iter().filter_map(|r| r.clamp_to(w, h)) {
        if rect.covers_output(w, h) {
            return None;
        }
        work.push(rect);
    }
    Some(work)
}

fn pairs(len: usize) -> impl Iterator<Item = (usize, usize)> {
    (0..len).flat_map(move |i| (i + 1..len).map(move |j| (i, j)))
}

fn overlap_split_penalty(combined: PhysicalRect, other: PhysicalRect) -> u64 {
    if !other.intersects(combined) || subtract_rect(other, combined).len() <= 1 {
        return 0;
    }
    other
        .union(combined)
        .area()
        .saturating_sub(other.area().saturating_add(combined.area()))
}

fn reduce_pair_cost(rects: &[PhysicalRect], i: usize, j: usize) -> u64 {
    let (a, b) = (rects[i], rects[j]);
    let combined = a.union(b);
    let base_cost = combined
        .area()
        .saturating_sub(a.area().saturating_add(b.area()));
    rects
        .iter()
        .enumerate()
        .filter(|&(k, _)| k != i && k != j)
        .fold(base_cost, |cost, (_, &other)| {
            cost.saturating_add(overlap_split_penalty(combined, other))
        })
}

fn cheapest_pair(rects: &[PhysicalRect]) -> (usize, usize) {
    pairs(rects.len())
        .min_by_key(|&(i, j)| reduce_pair_cost(rects, i, j))
        .expect("exceeding a positive clip cap requires at least two rectangles")
}

fn matching_edges(a: PhysicalRect, b: PhysicalRect) -> (bool, bool) {
    let touching_x = (a.right() == b.x || b.right() == a.x) && a.y == b.y && a.height == b.height;
    let touching_y = (a.bottom() == b.y || b.bottom() == a.y) && a.x == b.x && a.width == b.width;
    (touching_x, touching_y)
}

fn mergeable(a: PhysicalRect, b: PhysicalRect) -> bool {
    let (touching_x, touching_y) = matching_edges(a, b);
    a.intersects(b) || touching_x || touching_y
}

fn merge_pair(rects: &mut Vec<PhysicalRect>, (i, j): (usize, usize), size: (u32, u32)) -> bool {
    let combined = rects[i].union(rects[j]);
    if combined.covers_output(size.0, size.1) {
        return true;
    }
    rects[i] = combined;
    let _ = rects.swap_remove(j);
    false
}

enum OverlapStep {
    Unchanged,
    Resolved,
    CoveredOutput,
}

fn replace_with_split(rects: &mut Vec<PhysicalRect>, idx: usize, parts: &[PhysicalRect]) {
    if let Some((&first, rest)) = parts.split_first() {
        rects[idx] = first;
        rects.extend_from_slice(rest);
    } else {
        let _ = rects.swap_remove(idx);
    }
}

fn try_resolve_overlap_without_bloat(
    rects: &mut Vec<PhysicalRect>,
    (i, j): (usize, usize),
    budget: ((u32, u32), usize),
) -> OverlapStep {
    let (size, split_cap) = budget;
    let (a, b) = (rects[i], rects[j]);
    if a.contains(b) {
        let _ = rects.swap_remove(j);
        return OverlapStep::Resolved;
    }
    if b.contains(a) {
        rects[i] = b;
        let _ = rects.swap_remove(j);
        return OverlapStep::Resolved;
    }
    if a.union(b).area() <= a.area().saturating_add(b.area()) {
        return if merge_pair(rects, (i, j), size) {
            OverlapStep::CoveredOutput
        } else {
            OverlapStep::Resolved
        };
    }
    let parts_b = subtract_rect(b, a);
    let parts_a = subtract_rect(a, b);
    let (victim, parts) = if parts_b.len() <= parts_a.len() {
        (j, parts_b)
    } else {
        (i, parts_a)
    };
    if rects.len().saturating_sub(1).saturating_add(parts.len()) > split_cap {
        return OverlapStep::Unchanged;
    }
    replace_with_split(rects, victim, &parts);
    OverlapStep::Resolved
}

fn step_split_overlaps(
    rects: &mut Vec<PhysicalRect>,
    size: (u32, u32),
    split_cap: usize,
) -> OverlapStep {
    let candidates: Vec<_> = pairs(rects.len())
        .filter(|&(i, j)| mergeable(rects[i], rects[j]))
        .collect();
    for pair in candidates {
        let step = try_resolve_overlap_without_bloat(rects, pair, (size, split_cap));
        if !matches!(step, OverlapStep::Unchanged) {
            return step;
        }
    }
    OverlapStep::Unchanged
}

// Splitting L/T corner overlaps preserves hollow ring damage (e.g. adjacent window chrome
// strips or double-buffered shifting shadow bleeds) instead of unioning across interiors.
fn split_overlaps_in_place(
    rects: &mut Vec<PhysicalRect>,
    size: (u32, u32),
    split_cap: usize,
) -> bool {
    loop {
        match step_split_overlaps(rects, size, split_cap) {
            OverlapStep::CoveredOutput => return true,
            OverlapStep::Resolved => {}
            OverlapStep::Unchanged => return false,
        }
    }
}

fn merge_overlaps_in_place(rects: &mut Vec<PhysicalRect>, size: (u32, u32)) -> bool {
    while let Some(pair) = pairs(rects.len()).find(|&(i, j)| mergeable(rects[i], rects[j])) {
        if merge_pair(rects, pair, size) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DamageElementKey {
    WindowChrome(u64),
    WindowSurface { window_id: u64, surface_hash: u64 },
    PopupSurface(u64),
    OverrideRedirectSurface(u64),
    ImePopupSurface(u64),
    ShellPanel(u64),
    LayerSurface { layer_id: u64, surface_hash: u64 },
    LayerPopupSurface(u64),
    DndIconSurface(u64),
    ClientCursorSurface(u64),
    SoftwareCursor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedDamageElement {
    pub key: DamageElementKey,
    pub visual_bounds: PhysicalRect,
    pub content_bounds: Option<PhysicalRect>,
    pub blur_halo_bounds: Option<PhysicalRect>,
    pub chrome_ring_hole: Option<PhysicalRect>,
    pub state_hash: u64,
    pub surface_commit: Option<u64>,
    pub committed_damage: Option<Vec<PhysicalRect>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSceneGlobalState {
    pub physical_size: (u32, u32),
    pub scale_120: u32,
    pub transform: u8,
    pub mirror_of: Option<u64>,
    pub theme_revision: u64,
    pub wallpaper_generations: [Option<u64>; 2],
    pub active_workspace: u32,
    pub has_fullscreen: bool,
    pub shader_ctm_bits: Option<[u32; 9]>,
    pub force_full_frame: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSceneSnapshot {
    pub global: OutputSceneGlobalState,
    pub elements: Vec<TrackedDamageElement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DamageHistoryEntry {
    damage: FrameDamage,
    blur_halo_hit: bool,
}

impl DamageHistoryEntry {
    fn forces_full(&self) -> bool {
        self.damage.is_full()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DamageSlotKey {
    Scanout(u64),
    HdrRing(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDamageCommit {
    slot_key: DamageSlotKey,
    hdr_slot_key: Option<DamageSlotKey>,
    current_frame_damage: FrameDamage,
    blur_halo_hit: bool,
    snapshot: OutputSceneSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFrameDamagePlan {
    pub buffer_age: u32,
    pub current_frame_damage: FrameDamage,
    pub scanout_damage_clips: Option<Vec<PhysicalRect>>,
    pub render_damage_rects: Option<Vec<PhysicalRect>>,
    pub pending_commit: PendingDamageCommit,
}

#[derive(Debug, Clone)]
pub struct OutputDamageTracker {
    max_history: usize,
    max_clips: usize,
    history: VecDeque<DamageHistoryEntry>,
    slot_ages: HashMap<DamageSlotKey, u32>,
    prev_snapshot: Option<OutputSceneSnapshot>,
    scanout_synced: bool,
}

impl Default for OutputDamageTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputDamageTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(MAX_DAMAGE_HISTORY, MAX_DAMAGE_CLIPS)
    }

    #[must_use]
    pub fn with_limits(max_history: usize, max_clips: usize) -> Self {
        let cap = max_history.max(1);
        Self {
            max_history: cap,
            max_clips: max_clips.max(1),
            history: VecDeque::with_capacity(cap),
            slot_ages: HashMap::new(),
            prev_snapshot: None,
            scanout_synced: false,
        }
    }

    #[must_use]
    pub fn buffer_age_key(&self, slot_key: DamageSlotKey) -> u32 {
        self.slot_ages.get(&slot_key).copied().unwrap_or(0)
    }

    #[must_use]
    pub fn buffer_age(&self, slot_key: u64) -> u32 {
        self.buffer_age_key(DamageSlotKey::Scanout(slot_key))
    }

    #[must_use]
    pub fn prev_surface_commit(&self, key: DamageElementKey) -> Option<u64> {
        let prev = self.prev_snapshot.as_ref()?;
        prev.elements
            .iter()
            .find(|e| e.key == key)
            .and_then(|e| e.surface_commit)
    }

    #[must_use]
    pub const fn is_scanout_synced(&self) -> bool {
        self.scanout_synced
    }

    #[must_use]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    pub fn invalidate_full(&mut self) {
        self.history.clear();
        self.slot_ages.clear();
        self.prev_snapshot = None;
        self.scanout_synced = false;
    }

    pub fn invalidate_slot_key(&mut self, slot_key: DamageSlotKey) {
        let _ = self.slot_ages.remove(&slot_key);
    }

    pub fn invalidate_slot(&mut self, slot_key: u64) {
        self.invalidate_slot_key(DamageSlotKey::Scanout(slot_key));
    }

    pub fn reset_buffer_ages(&mut self) {
        self.slot_ages.clear();
    }

    #[must_use]
    pub fn plan_frame_with_hdr(
        &self,
        slot_key: DamageSlotKey,
        hdr_slot_key: Option<DamageSlotKey>,
        snapshot: OutputSceneSnapshot,
    ) -> OutputFrameDamagePlan {
        let size = snapshot.global.physical_size;
        let current = self.diff_current_frame(&snapshot);

        // Scanout KMS `FB_DAMAGE_CLIPS`: current frame's damage relative to the frame currently
        // scanning out on screen. When unsynced, full-frame, or empty, pass `None` so KMS resets
        // `FB_DAMAGE_CLIPS` cleanly to `0`.
        let scanout_damage_clips = if !self.scanout_synced {
            None
        } else {
            match &current.damage {
                FrameDamage::Full => None,
                FrameDamage::Rects(rects) if rects.is_empty() => None,
                FrameDamage::Rects(rects) => Some(rects.clone()),
            }
        };

        // Render GPU damage: union of the last `buffer_age` frames (`age - 1` past frames plus
        // current frame) so every pixel stale in either the scanout slot or HDR ring slot is re-rendered.
        let primary_age = self.buffer_age_key(slot_key);
        let buffer_age = match hdr_slot_key {
            None => primary_age,
            Some(hdr_key) => {
                let hdr_age = self.buffer_age_key(hdr_key);
                if primary_age == 0 || hdr_age == 0 {
                    0
                } else {
                    primary_age.max(hdr_age)
                }
            }
        };
        let render_damage = self.compute_render_damage(buffer_age, &current, size);

        let render_damage_rects = match render_damage {
            FrameDamage::Full => None,
            FrameDamage::Rects(rects) => Some(rects),
        };

        OutputFrameDamagePlan {
            buffer_age,
            current_frame_damage: current.damage.clone(),
            scanout_damage_clips,
            render_damage_rects,
            pending_commit: PendingDamageCommit {
                slot_key,
                hdr_slot_key,
                current_frame_damage: current.damage,
                blur_halo_hit: current.blur_halo_hit,
                snapshot,
            },
        }
    }

    #[must_use]
    pub fn plan_frame(
        &self,
        slot_key: u64,
        snapshot: OutputSceneSnapshot,
    ) -> OutputFrameDamagePlan {
        self.plan_frame_with_hdr(DamageSlotKey::Scanout(slot_key), None, snapshot)
    }

    pub fn commit(&mut self, pending: PendingDamageCommit) {
        if self.history.len() == self.max_history {
            let _ = self.history.pop_front();
        }
        self.history.push_back(DamageHistoryEntry {
            damage: pending.current_frame_damage,
            blur_halo_hit: pending.blur_halo_hit,
        });

        for (&key, age) in &mut self.slot_ages {
            if key != pending.slot_key && Some(key) != pending.hdr_slot_key {
                *age = age.saturating_add(1);
            }
        }
        self.slot_ages.insert(pending.slot_key, 1);
        if let Some(hdr_key) = pending.hdr_slot_key {
            self.slot_ages.insert(hdr_key, 1);
        }
        self.prev_snapshot = Some(pending.snapshot);
        self.scanout_synced = true;
    }

    #[must_use]
    pub fn dirty_backdrop_panels(
        &self,
        current: &OutputSceneSnapshot,
    ) -> Option<std::collections::HashSet<u64>> {
        let size = current.global.physical_size;
        if empty_size(size) || current.global.force_full_frame {
            return None;
        }
        let prev = self.prev_snapshot.as_ref()?;
        if prev.global != current.global {
            return None;
        }
        let changed = scene::changed_regions(prev, current)?;
        Some(changed.dirty_backdrop_panels)
    }

    fn diff_current_frame(&self, current: &OutputSceneSnapshot) -> DamageHistoryEntry {
        let full = DamageHistoryEntry {
            damage: FrameDamage::Full,
            blur_halo_hit: true,
        };
        let size = current.global.physical_size;
        if empty_size(size) || current.global.force_full_frame {
            return full;
        }
        let Some(prev) = self.prev_snapshot.as_ref() else {
            return full;
        };
        if prev.global != current.global {
            return full;
        }

        let Some(changed) = scene::changed_regions(prev, current) else {
            return full;
        };
        let damage = if changed.rects.is_empty() {
            FrameDamage::Rects(Vec::new())
        } else {
            coalesce_damage_rects(&changed.rects, size.0, size.1, self.max_clips)
        };
        DamageHistoryEntry {
            damage,
            blur_halo_hit: changed.blur_halo_hit,
        }
    }

    fn compute_render_damage(
        &self,
        buffer_age: u32,
        current: &DamageHistoryEntry,
        size: (u32, u32),
    ) -> FrameDamage {
        if buffer_age == 0 || current.forces_full() {
            return FrameDamage::Full;
        }
        if usize::try_from(buffer_age).unwrap_or(usize::MAX) > self.max_history {
            return FrameDamage::Full;
        }
        if buffer_age == 1 {
            return current.damage.clone();
        }
        let needed_past = usize::try_from(buffer_age - 1).unwrap_or(usize::MAX);
        if needed_past > self.history.len() {
            return FrameDamage::Full;
        }

        self.union_history(&current.damage, needed_past, size)
    }

    fn union_history(
        &self,
        current_frame_damage: &FrameDamage,
        needed_past: usize,
        size: (u32, u32),
    ) -> FrameDamage {
        let mut combined: Vec<PhysicalRect> = Vec::new();
        if let FrameDamage::Rects(cur_rects) = current_frame_damage {
            combined.extend_from_slice(cur_rects);
        }
        for past in self.history.iter().rev().take(needed_past) {
            match &past.damage {
                FrameDamage::Full => return FrameDamage::Full,
                FrameDamage::Rects(past_rects) => combined.extend_from_slice(past_rects),
            }
        }
        coalesce_damage_rects(&combined, size.0, size.1, self.max_clips)
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::Rect;
    use kylver_gpu::{OutputTransform, PhysicalRect};

    use super::{
        DamageElementKey, DrmModeRect, FrameDamage, MAX_DAMAGE_CLIPS, OutputDamageTracker,
        OutputSceneGlobalState, OutputSceneSnapshot, TrackedDamageElement, coalesce_damage_rects,
        drm_mode_rects_from_physical, encode_drm_mode_rects, project_buffer_damage_to_logical,
        project_logical_rect_to_physical,
    };

    fn base_global(w: u32, h: u32) -> OutputSceneGlobalState {
        OutputSceneGlobalState {
            physical_size: (w, h),
            scale_120: 120,
            transform: 0,
            mirror_of: None,
            theme_revision: 1,
            wallpaper_generations: [None, None],
            active_workspace: 1,
            has_fullscreen: false,
            shader_ctm_bits: None,
            force_full_frame: false,
        }
    }

    fn window_elem(
        id: u64,
        bounds: PhysicalRect,
        commit: u64,
        damage: Option<Vec<PhysicalRect>>,
    ) -> TrackedDamageElement {
        TrackedDamageElement {
            key: DamageElementKey::WindowSurface {
                window_id: id,
                surface_hash: id,
            },
            visual_bounds: bounds,
            content_bounds: Some(bounds),
            blur_halo_bounds: None,
            chrome_ring_hole: None,
            state_hash: 1,
            surface_commit: Some(commit),
            committed_damage: damage,
        }
    }

    #[test]
    fn drm_mode_rect_encodes_exclusive_bottom_right_kernel_abi() {
        let rects = [
            PhysicalRect::new(10, 20, 100, 50),
            PhysicalRect::new(0, 0, 0, 10), // empty -> skipped
            PhysicalRect::new(300, 400, 64, 32),
        ];
        let mode_rects = drm_mode_rects_from_physical(&rects);
        assert_eq!(
            mode_rects,
            vec![
                DrmModeRect {
                    x1: 10,
                    y1: 20,
                    x2: 110,
                    y2: 70,
                },
                DrmModeRect {
                    x1: 300,
                    y1: 400,
                    x2: 364,
                    y2: 432,
                },
            ]
        );

        let bytes = encode_drm_mode_rects(&rects);
        assert_eq!(bytes.len(), 32);
        let decode_i32 = |off: usize| -> i32 {
            let arr: [u8; 4] = bytes[off..off + 4].try_into().expect("4-byte slice");
            i32::from_ne_bytes(arr)
        };
        for (index, expected) in [10, 20, 110, 70, 300, 400, 364, 432]
            .into_iter()
            .enumerate()
        {
            assert_eq!(decode_i32(index * 4), expected, "word {index}");
        }
    }

    #[test]
    fn project_logical_rect_handles_all_eight_output_transforms_and_fractional_scale() {
        let all_transforms = [
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
            OutputTransform::Flipped,
            OutputTransform::Flipped90,
            OutputTransform::Flipped180,
            OutputTransform::Flipped270,
        ];

        // 1920x1080 physical at 1.5x -> logical 1280x720 (or 720x1280 when axes swapped).
        let phys = (1920_u32, 1080_u32);
        let scale = 1.5_f32;
        let top_left = Rect::new(0.0, 0.0, 100.0, 60.0);

        for transform in all_transforms {
            let logical_size = if transform.swaps_axes() {
                [720.0_f32, 1280.0_f32]
            } else {
                [1280.0_f32, 720.0_f32]
            };
            let proj =
                project_logical_rect_to_physical(top_left, logical_size, phys, scale, transform, 0)
                    .expect("non-empty projected rect");
            assert!(proj.right() <= phys.0 && proj.bottom() <= phys.1);
            let expected = if transform.swaps_axes() {
                (90, 150)
            } else {
                (150, 90)
            };
            assert_eq!(
                (proj.width, proj.height),
                expected,
                "transform={transform:?}"
            );
        }
        assert_projected_corners(top_left, phys, scale);
    }

    fn assert_projected_corners(top_left: Rect, phys: (u32, u32), scale: f32) {
        // Exact corners, with logical dimensions independent of swaps_axes().
        let landscape = [1280.0, 720.0];
        let portrait = [720.0, 1280.0];
        for (transform, logical, expected) in [
            (
                OutputTransform::Normal,
                landscape,
                PhysicalRect::new(0, 0, 150, 90),
            ),
            (
                OutputTransform::Rotate180,
                landscape,
                PhysicalRect::new(1920 - 150, 1080 - 90, 150, 90),
            ),
            (
                OutputTransform::Rotate90,
                portrait,
                PhysicalRect::new(0, 1080 - 150, 90, 150),
            ),
            (
                OutputTransform::Rotate270,
                portrait,
                PhysicalRect::new(1920 - 90, 0, 90, 150),
            ),
            (
                OutputTransform::Flipped,
                landscape,
                PhysicalRect::new(1920 - 150, 0, 150, 90),
            ),
        ] {
            assert_eq!(
                project_logical_rect_to_physical(top_left, logical, phys, scale, transform, 0),
                Some(expected),
                "{transform:?}"
            );
        }
    }

    #[test]
    fn project_buffer_damage_respects_viewport_crop_and_buffer_transform() {
        // Buffer 200x100 cropped to right half [0.5..1.0, 0.0..1.0] drawn at dst (100, 50, 200, 100).
        let dst = Rect::new(100.0, 50.0, 200.0, 100.0);
        let crop = Rect::new(0.5, 0.0, 0.5, 1.0);

        // Damage strictly in left half (outside crop) -> None.
        assert_eq!(
            project_buffer_damage_to_logical(
                (10, 10, 40, 20),
                (200, 100),
                crop,
                OutputTransform::Normal,
                dst
            ),
            None
        );

        // Damage spanning [100..150, 20..40] (first half of cropped region) -> dst [100..200, 70..90].
        let mapped = project_buffer_damage_to_logical(
            (100, 20, 50, 20),
            (200, 100),
            crop,
            OutputTransform::Normal,
            dst,
        )
        .expect("visible cropped damage");
        assert_projection(mapped, Rect::new(100.0, 70.0, 100.0, 20.0));

        // Rotate180 maps top-left (0, 0, 20, 10) of 200x100 buffer to bottom-right of dst.
        let rot180 = project_buffer_damage_to_logical(
            (0, 0, 20, 10),
            (200, 100),
            Rect::new(0.0, 0.0, 1.0, 1.0),
            OutputTransform::Rotate180,
            Rect::new(0.0, 0.0, 200.0, 100.0),
        )
        .expect("rot180 damage");
        assert_projection(rot180, Rect::new(180.0, 90.0, 20.0, 10.0));
    }

    fn assert_projection(actual: Rect, expected: Rect) {
        for (value, target) in [
            (actual.x, expected.x),
            (actual.y, expected.y),
            (actual.width, expected.width),
            (actual.height, expected.height),
        ] {
            assert!((value - target).abs() < 1e-3, "{actual:?} vs {expected:?}");
        }
    }

    #[test]
    fn coalesce_damage_clamps_merges_overlaps_and_enforces_clip_cap() {
        // Generate 30 small scattered disjoint rects -> must cap cleanly to <= MAX_DAMAGE_CLIPS
        // and stay pairwise disjoint while covering every original rect.
        let mut scattered = Vec::new();
        for i in 0..30_u32 {
            let x = (i % 10) * 180 + 10;
            let y = (i / 10) * 300 + 10;
            scattered.push(PhysicalRect::new(x, y, 20, 20));
        }

        let FrameDamage::Rects(coalesced) =
            coalesce_damage_rects(&scattered, 1920, 1080, MAX_DAMAGE_CLIPS)
        else {
            panic!("scattered small rects should remain partial");
        };
        assert!(coalesced.len() <= MAX_DAMAGE_CLIPS);
        assert!(!coalesced.is_empty());

        // Every original rect must be completely contained in at least one coalesced rect,
        // and all coalesced rects must be pairwise disjoint and in-bounds.
        for orig in &scattered {
            assert!(
                coalesced.iter().any(|c| c.contains(*orig)),
                "coalesced clips dropped original damage {orig:?}"
            );
        }
        for i in 0..coalesced.len() {
            assert!(coalesced[i].right() <= 1920 && coalesced[i].bottom() <= 1080);
            for j in (i + 1)..coalesced.len() {
                assert!(
                    !coalesced[i].intersects(coalesced[j]),
                    "coalesced clips must be pairwise disjoint: {:?} vs {:?}",
                    coalesced[i],
                    coalesced[j]
                );
            }
        }

        // Full-output coverage collapses to FrameDamage::Full.
        let full = coalesce_damage_rects(
            &[PhysicalRect::new(0, 0, 2000, 1200)],
            1920,
            1080,
            MAX_DAMAGE_CLIPS,
        );
        assert_eq!(full, FrameDamage::Full);
    }

    #[test]
    fn multi_buffer_swapchain_buffer_ages_0_1_2_3_and_overflow_history() {
        let mut tracker = OutputDamageTracker::with_limits(3, MAX_DAMAGE_CLIPS);
        let global = base_global(1920, 1080);
        let win_bounds = PhysicalRect::new(100, 100, 800, 600);

        let snap = |commit: u64, dmg: Option<Vec<PhysicalRect>>| OutputSceneSnapshot {
            global: global.clone(),
            elements: vec![window_elem(1, win_bounds, commit, dmg)],
        };

        // Frame 1 -> slot A (age 0 => full render & full scanout).
        let p1 = tracker.plan_frame(10, snap(1, None));
        assert_eq!(p1.buffer_age, 0);
        assert_eq!(p1.scanout_damage_clips, None);
        assert_eq!(p1.render_damage_rects, None);
        tracker.commit(p1.pending_commit);
        assert_eq!(tracker.buffer_age(10), 1);

        // Frame 2 -> slot B (age 0 => full render for brand-new slot B, but scanout carries D2!).
        let d2 = PhysicalRect::new(120, 120, 40, 40);
        let p2 = tracker.plan_frame(20, snap(2, Some(vec![d2])));
        assert_eq!(p2.buffer_age, 0);
        assert_eq!(p2.scanout_damage_clips, Some(vec![d2]));
        assert_eq!(p2.render_damage_rects, None);
        tracker.commit(p2.pending_commit);
        assert_eq!(tracker.buffer_age(10), 2);
        assert_eq!(tracker.buffer_age(20), 1);

        // Frame 3 -> slot C (age 0 => full render for slot C, scanout carries D3).
        let d3 = PhysicalRect::new(300, 200, 50, 50);
        let p3 = tracker.plan_frame(30, snap(3, Some(vec![d3])));
        assert_eq!(p3.buffer_age, 0);
        assert_eq!(p3.scanout_damage_clips, Some(vec![d3]));
        assert_eq!(p3.render_damage_rects, None);
        tracker.commit(p3.pending_commit);
        assert_eq!(tracker.buffer_age(10), 3);
        assert_eq!(tracker.buffer_age(20), 2);
        assert_eq!(tracker.buffer_age(30), 1);

        // Frame 4 -> slot A (age 3 => triple-buffered! Render = D2 ∪ D3 ∪ D4; Scanout = D4 only!).
        let d4 = PhysicalRect::new(500, 300, 60, 60);
        let p4 = tracker.plan_frame(10, snap(4, Some(vec![d4])));
        assert_eq!(p4.buffer_age, 3);
        assert_eq!(p4.scanout_damage_clips, Some(vec![d4]));
        assert_eq!(p4.render_damage_rects, Some(vec![d2, d3, d4]));
        tracker.commit(p4.pending_commit);
        assert_eq!(tracker.buffer_age(10), 1);
        assert_eq!(tracker.buffer_age(20), 3);
        assert_eq!(tracker.buffer_age(30), 2);

        // Frame 5 -> slot A again (age 1 => Render = D5 only; Scanout = D5 only!).
        let d5 = PhysicalRect::new(700, 400, 30, 30);
        let p5 = tracker.plan_frame(10, snap(5, Some(vec![d5])));
        assert_eq!(p5.buffer_age, 1);
        assert_eq!(p5.scanout_damage_clips, Some(vec![d5]));
        assert_eq!(p5.render_damage_rects, Some(vec![d5]));
        tracker.commit(p5.pending_commit);
        assert_eq!(tracker.buffer_age(20), 4);
        assert_eq!(tracker.buffer_age(30), 3);

        // Frame 6 -> slot B (age 4 > max_history 3 => history insufficient => full render fallback,
        // while scanout still carries only D6!).
        let d6 = PhysicalRect::new(150, 150, 20, 20);
        let p6 = tracker.plan_frame(20, snap(6, Some(vec![d6])));
        assert_eq!(p6.buffer_age, 4);
        assert_eq!(p6.scanout_damage_clips, Some(vec![d6]));
        assert_eq!(p6.render_damage_rects, None);
    }

    #[test]
    fn full_damage_fallback_on_modeset_animation_overview_crossfade_and_direct_scanout() {
        let mut tracker = OutputDamageTracker::new();
        // Warm up 2-buffer swapchain so partial damage is active.
        let p1 = tracker.plan_frame(1, window_snapshot(base_global(1920, 1080), 1, None));
        tracker.commit(p1.pending_commit);
        let p2 = tracker.plan_frame(
            2,
            window_snapshot(
                base_global(1920, 1080),
                2,
                Some(vec![PhysicalRect::new(110, 110, 20, 20)]),
            ),
        );
        tracker.commit(p2.pending_commit);
        let p3 = tracker.plan_frame(
            1,
            window_snapshot(
                base_global(1920, 1080),
                3,
                Some(vec![PhysicalRect::new(130, 130, 20, 20)]),
            ),
        );
        assert!(p3.render_damage_rects.is_some());
        assert!(p3.scanout_damage_clips.is_some());
        tracker.commit(p3.pending_commit);

        // 1. Animation / overview / crossfade active (`force_full_frame = true`) -> full damage
        //    and KMS `FB_DAMAGE_CLIPS` cleared to `None` (0).
        let mut anim_global = base_global(1920, 1080);
        anim_global.force_full_frame = true;
        let p_anim = tracker.plan_frame(2, window_snapshot(anim_global, 4, None));
        assert_eq!(p_anim.scanout_damage_clips, None);
        assert_eq!(p_anim.render_damage_rects, None);
        tracker.commit(p_anim.pending_commit);

        // Next frame on slot 1 (age 2) sees `FrameDamage::Full` in history -> must also full-render!
        let p_post_anim = tracker.plan_frame(
            1,
            window_snapshot(
                base_global(1920, 1080),
                5,
                Some(vec![PhysicalRect::new(150, 150, 10, 10)]),
            ),
        );
        assert_eq!(p_post_anim.render_damage_rects, None);
        assert_eq!(p_post_anim.scanout_damage_clips, None); // prev.global.force_full_frame differed!
        tracker.commit(p_post_anim.pending_commit);

        // 2. Modeset / scale / transform change -> full damage.
        let mut scaled_global = base_global(1920, 1080);
        scaled_global.scale_120 = 180;
        let p_scale = tracker.plan_frame(2, window_snapshot(scaled_global, 6, None));
        assert_eq!(p_scale.scanout_damage_clips, None);
        assert_eq!(p_scale.render_damage_rects, None);

        // 3. Direct Scanout transition calls `invalidate_full()` -> resets scanout sync & ages.
        tracker.invalidate_full();
        assert!(!tracker.is_scanout_synced());
        for slot in [1, 2] {
            assert_eq!(tracker.buffer_age(slot), 0);
        }
        assert_eq!(tracker.history_len(), 0);
        let p_after_ds = tracker.plan_frame(
            1,
            window_snapshot(
                base_global(1920, 1080),
                7,
                Some(vec![PhysicalRect::new(110, 110, 10, 10)]),
            ),
        );
        assert_eq!(p_after_ds.scanout_damage_clips, None);
        assert_eq!(p_after_ds.render_damage_rects, None);
    }

    fn window_snapshot(
        global: OutputSceneGlobalState,
        commit: u64,
        dmg: Option<Vec<PhysicalRect>>,
    ) -> OutputSceneSnapshot {
        let win_bounds = PhysicalRect::new(100, 100, 400, 300);
        OutputSceneSnapshot {
            global,
            elements: vec![window_elem(1, win_bounds, commit, dmg)],
        }
    }

    #[test]
    fn frosted_glass_blur_halo_expands_scanout_damage_and_triggers_safe_gpu_fallback() {
        let mut tracker = OutputDamageTracker::new();
        let global = base_global(1920, 1080);
        let bar_bounds = PhysicalRect::new(0, 0, 1920, 36);
        let bar_halo = PhysicalRect::new(0, 0, 1920, 60); // 24px blur halo below top bar
        let win_bounds = PhysicalRect::new(0, 0, 1920, 1080);

        let make_snap = |commit: u64, dmg: Option<Vec<PhysicalRect>>| OutputSceneSnapshot {
            global: global.clone(),
            elements: vec![
                window_elem(1, win_bounds, commit, dmg),
                TrackedDamageElement {
                    key: DamageElementKey::ShellPanel(7),
                    visual_bounds: bar_bounds,
                    content_bounds: Some(bar_bounds),
                    blur_halo_bounds: Some(bar_halo),
                    chrome_ring_hole: None,
                    state_hash: 99,
                    surface_commit: None,
                    committed_damage: None,
                },
            ],
        };

        // Warm up single slot (age 1).
        let p1 = tracker.plan_frame(1, make_snap(1, None));
        tracker.commit(p1.pending_commit);

        // Damage strictly below blur halo (y = 200..240) -> partial compositing STAYS ACTIVE!
        let disjoint = PhysicalRect::new(100, 200, 200, 40);
        let snap2 = make_snap(2, Some(vec![disjoint]));
        assert_eq!(
            tracker.dirty_backdrop_panels(&snap2),
            Some(std::collections::HashSet::new())
        );
        let p2 = tracker.plan_frame(1, snap2);
        assert_eq!(p2.scanout_damage_clips, Some(vec![disjoint]));
        assert_eq!(p2.render_damage_rects, Some(vec![disjoint]));
        tracker.commit(p2.pending_commit);

        // Damage intersecting blur halo (y = 48..80 overlaps halo y = 0..60):
        // - Both scanout and GPU render damage expand to cover the frosted bar visual bounds +
        //   actual commit while excluding unrelated pixels elsewhere in the halo band.
        let near_bar = PhysicalRect::new(100, 48, 200, 32);
        let snap3 = make_snap(3, Some(vec![near_bar]));
        assert_eq!(
            tracker.dirty_backdrop_panels(&snap3),
            Some(std::collections::HashSet::from([7]))
        );
        let p3 = tracker.plan_frame(1, snap3);
        let scanout = p3
            .scanout_damage_clips
            .as_ref()
            .expect("expanded partial scanout clips");
        assert!(rect_covered_by(bar_bounds, scanout));
        assert!(rect_covered_by(near_bar, scanout));
        assert!(!rect_covered_by(bar_halo, scanout));
        let render = p3
            .render_damage_rects
            .as_ref()
            .expect("bounded partial render damage");
        assert!(rect_covered_by(bar_bounds, render));
        assert!(rect_covered_by(near_bar, render));
        assert!(!rect_covered_by(bar_halo, render));
        assert!(render.iter().all(|r| r.height < 1080));
    }

    fn rect_covered_by(rect: PhysicalRect, clips: &[PhysicalRect]) -> bool {
        let mut remaining = vec![rect];
        for &clip in clips {
            remaining = remaining
                .into_iter()
                .flat_map(|r| super::subtract_rect(r, clip))
                .collect();
        }
        remaining.is_empty()
    }

    #[test]
    fn z_order_restack_and_uncommitted_plan_isolation() {
        let mut tracker = OutputDamageTracker::new();
        let global = base_global(1920, 1080);
        let b1 = PhysicalRect::new(100, 100, 300, 300);
        let b2 = PhysicalRect::new(200, 200, 300, 300);

        let snap_ab = OutputSceneSnapshot {
            global: global.clone(),
            elements: vec![window_elem(1, b1, 1, None), window_elem(2, b2, 1, None)],
        };
        let p1 = tracker.plan_frame(1, snap_ab.clone());
        tracker.commit(p1.pending_commit);

        // Uncommitted plan (e.g. KMS EBUSY) must NOT mutate ages or prev_snapshot.
        let p_aborted = tracker.plan_frame(
            2,
            OutputSceneSnapshot {
                global: global.clone(),
                elements: vec![
                    window_elem(1, b1, 2, Some(vec![PhysicalRect::new(110, 110, 10, 10)])),
                    window_elem(2, b2, 1, None),
                ],
            },
        );
        drop(p_aborted);
        assert_eq!(tracker.buffer_age(1), 1);
        assert_eq!(tracker.buffer_age(2), 0);
        assert_eq!(
            tracker.prev_surface_commit(DamageElementKey::WindowSurface {
                window_id: 1,
                surface_hash: 1,
            }),
            Some(1)
        );

        // Swapping z-order (2 below 1) triggers conservative full-frame damage.
        let snap_ba = OutputSceneSnapshot {
            global,
            elements: vec![window_elem(2, b2, 1, None), window_elem(1, b1, 1, None)],
        };
        let p_restack = tracker.plan_frame(1, snap_ba);
        assert_eq!(p_restack.scanout_damage_clips, None);
        assert_eq!(p_restack.render_damage_rects, None);
    }

    #[test]
    fn frosted_panel_own_foreground_commit_keeps_partial_gpu_and_scanout_damage() {
        let mut tracker = OutputDamageTracker::new();
        let global = base_global(1920, 1080);
        let full = PhysicalRect::new(0, 0, 1920, 1080);
        let card_halo = PhysicalRect::new(1500, 32, 400, 420);
        let btn_a = PhysicalRect::new(1540, 80, 96, 32);
        let btn_b = PhysicalRect::new(1540, 130, 96, 32);

        let make_snap =
            |panel_commit: u64, panel_dmg: Option<Vec<PhysicalRect>>| OutputSceneSnapshot {
                global: global.clone(),
                elements: vec![
                    window_elem(1, full, 1, None),
                    TrackedDamageElement {
                        key: DamageElementKey::ShellPanel(42),
                        visual_bounds: full,
                        content_bounds: Some(full),
                        blur_halo_bounds: Some(card_halo),
                        chrome_ring_hole: None,
                        state_hash: 77,
                        surface_commit: Some(panel_commit),
                        committed_damage: panel_dmg,
                    },
                ],
            };

        // Warm up two swapchain slots (double buffered).
        let p1 = tracker.plan_frame(1, make_snap(1, None));
        tracker.commit(p1.pending_commit);
        let p2 = tracker.plan_frame(2, make_snap(1, None));
        tracker.commit(p2.pending_commit);

        // Hover btn_a inside the frosted panel card: nothing behind the panel changed, so
        // both KMS scanout clips and GPU render damage stay tightly scoped to btn_a.
        let p3 = tracker.plan_frame(1, make_snap(2, Some(vec![btn_a])));
        assert_eq!(p3.scanout_damage_clips, Some(vec![btn_a]));
        assert_eq!(p3.render_damage_rects, Some(vec![btn_a]));
        tracker.commit(p3.pending_commit);

        // Next frame on slot 2 (age 2) hovers btn_b: scanout sees btn_b, GPU sees btn_a U btn_b.
        let p4 = tracker.plan_frame(2, make_snap(3, Some(vec![btn_b])));
        assert_eq!(p4.scanout_damage_clips, Some(vec![btn_b]));
        let render4 = p4
            .render_damage_rects
            .as_ref()
            .expect("double-buffered panel foreground hover must stay partial");
        assert!(render4.iter().any(|r| r.contains(btn_a)));
        assert!(render4.iter().any(|r| r.contains(btn_b)));
        assert!(!render4.iter().any(|r| r.contains(full)));
    }

    #[test]
    fn lower_panel_commit_invalidates_upper_panel_halo_across_double_buffer_slots() {
        let mut tracker = OutputDamageTracker::new();
        let global = base_global(1920, 1080);
        let bar_rect = PhysicalRect::new(0, 0, 1920, 36);
        let popup_rect = PhysicalRect::new(1500, 20, 400, 300);
        let popup_halo = PhysicalRect::new(1480, 0, 440, 340);
        let bar_hit = PhysicalRect::new(1600, 4, 48, 28);
        let popup_btn = PhysicalRect::new(1540, 80, 80, 28);

        let snap = |bar_seq, bar_dmg, pop_seq, pop_dmg| OutputSceneSnapshot {
            global: global.clone(),
            elements: vec![
                TrackedDamageElement {
                    key: DamageElementKey::ShellPanel(1),
                    visual_bounds: bar_rect,
                    content_bounds: Some(bar_rect),
                    blur_halo_bounds: Some(bar_rect),
                    chrome_ring_hole: None,
                    state_hash: 1,
                    surface_commit: Some(bar_seq),
                    committed_damage: bar_dmg,
                },
                TrackedDamageElement {
                    key: DamageElementKey::ShellPanel(2),
                    visual_bounds: popup_rect,
                    content_bounds: Some(popup_rect),
                    blur_halo_bounds: Some(popup_halo),
                    chrome_ring_hole: None,
                    state_hash: 2,
                    surface_commit: Some(pop_seq),
                    committed_damage: pop_dmg,
                },
            ],
        };

        let p1 = tracker.plan_frame(1, snap(1, None, 1, None));
        tracker.commit(p1.pending_commit);
        let p2 = tracker.plan_frame(2, snap(1, None, 1, None));
        tracker.commit(p2.pending_commit);

        // Lower panel (bar) updates inside upper panel's (popup) halo -> bounded partial damage
        // covering the bar hit and popup visual bounds (not unrelated halo pixels or full screen).
        let full = PhysicalRect::new(0, 0, 1920, 1080);
        let p3 = tracker.plan_frame(1, snap(2, Some(vec![bar_hit]), 1, None));
        let render3 = p3
            .render_damage_rects
            .as_ref()
            .expect("halo hit must stay bounded partial damage");
        assert!(rect_covered_by(bar_hit, render3));
        assert!(rect_covered_by(popup_rect, render3));
        assert!(!render3.iter().any(|r| r.contains(full)));
        tracker.commit(p3.pending_commit);

        // Next frame on slot 2 (age 2) unions p3's expanded damage with popup_btn.
        let p4 = tracker.plan_frame(2, snap(2, None, 2, Some(vec![popup_btn])));
        let render4 = p4
            .render_damage_rects
            .as_ref()
            .expect("age-2 slot after halo hit must stay bounded partial damage");
        assert!(rect_covered_by(popup_rect, render4));
        assert!(rect_covered_by(popup_btn, render4));
        assert!(!render4.iter().any(|r| r.contains(full)));
        tracker.commit(p4.pending_commit);

        // Once both slots pass the halo hit, upper panel foreground hover returns to partial.
        let p5 = tracker.plan_frame(1, snap(2, None, 3, Some(vec![popup_btn])));
        assert_eq!(p5.render_damage_rects, Some(vec![popup_btn]));
    }

    #[test]
    fn window_chrome_nine_slice_ring_damage_excludes_interior_and_handles_bleed_growth() {
        let mut tracker = OutputDamageTracker::new();
        let global = base_global(3840, 2160);
        let content = PhysicalRect::new(100, 100, 1800, 1900);
        let interior = PhysicalRect::new(300, 300, 1400, 1500);

        let make_ring = |bleed: u32| -> (PhysicalRect, PhysicalRect) {
            let x0 = content.x - bleed;
            let y0 = content.y - bleed;
            let x1 = content.right() + bleed;
            let y1 = content.bottom() + bleed;
            let visual = PhysicalRect::new(x0, y0, x1 - x0, y1 - y0);
            let band = bleed + 40;
            let hole = PhysicalRect::new(
                x0 + band,
                y0 + band,
                (x1 - x0) - band * 2,
                (y1 - y0) - band * 2,
            );
            (visual, hole)
        };

        let make_snap = |bleed: u32, commit: u64, state_hash: u64, ring: bool| {
            let (visual, hole) = make_ring(bleed);
            OutputSceneSnapshot {
                global: global.clone(),
                elements: vec![TrackedDamageElement {
                    key: DamageElementKey::WindowChrome(7),
                    visual_bounds: visual,
                    content_bounds: Some(content),
                    blur_halo_bounds: None,
                    chrome_ring_hole: ring.then_some(hole),
                    state_hash,
                    surface_commit: ring.then_some(commit),
                    committed_damage: None,
                }],
            }
        };

        // Prime double-buffered slots.
        let p1 = tracker.plan_frame(1, make_snap(40, 1, 100, true));
        tracker.commit(p1.pending_commit);
        let p2 = tracker.plan_frame(2, make_snap(40, 1, 100, true));
        tracker.commit(p2.pending_commit);

        // Focus transition bumps decoration commit AND expands shadow bleed 40 -> 45 px:
        // damage must cover the union of old & new ring strips while leaving the interior untouched.
        let p3 = tracker.plan_frame(1, make_snap(45, 2, 100, true));
        let render3 = p3
            .render_damage_rects
            .as_ref()
            .expect("ring transition must stay partial");
        assert!(!render3.is_empty());
        assert!(
            render3.iter().all(|r| !r.intersects(interior)),
            "window interior must not be damaged by 9-slice decoration transition: {render3:?}"
        );
        let top_edge_expanded = PhysicalRect::new(55, 55, 1890, 5);
        assert!(render3.iter().any(|r| r.intersects(top_edge_expanded)));
        tracker.commit(p3.pending_commit);

        // Structural state_hash change (e.g. move/opacity/radius) still falls back to full bounds.
        let p4 = tracker.plan_frame(2, make_snap(45, 3, 200, true));
        let render4 = p4
            .render_damage_rects
            .as_ref()
            .expect("bounded full window");
        assert!(render4.iter().any(|r| r.contains(interior)));
    }

    #[test]
    fn damage_slot_key_namespaces_isolate_scanout_and_hdr_ring_and_commit_atomically() {
        use super::DamageSlotKey;

        let mut tracker = OutputDamageTracker::new();
        let make_snap = |commit: u64, rect: PhysicalRect| OutputSceneSnapshot {
            global: base_global(1920, 1080),
            elements: vec![TrackedDamageElement {
                key: DamageElementKey::WindowChrome(1),
                visual_bounds: rect,
                content_bounds: Some(rect),
                blur_halo_bounds: None,
                chrome_ring_hole: None,
                state_hash: 1,
                surface_commit: Some(commit),
                committed_damage: None,
            }],
        };

        let r1 = PhysicalRect::new(0, 0, 100, 100);
        let r2 = PhysicalRect::new(200, 200, 50, 50);
        let p1 = tracker.plan_frame_with_hdr(
            DamageSlotKey::Scanout(1),
            Some(DamageSlotKey::HdrRing(1)),
            make_snap(1, r1),
        );
        assert!(p1.render_damage_rects.is_none());
        tracker.commit(p1.pending_commit);
        assert_eq!(tracker.buffer_age_key(DamageSlotKey::Scanout(1)), 1);
        assert_eq!(tracker.buffer_age_key(DamageSlotKey::HdrRing(1)), 1);
        assert_eq!(tracker.buffer_age_key(DamageSlotKey::HdrRing(2)), 0);

        let p2 = tracker.plan_frame_with_hdr(
            DamageSlotKey::Scanout(1),
            Some(DamageSlotKey::HdrRing(2)),
            make_snap(2, r2),
        );
        // Scanout(1) is known, HdrRing(2) is brand new -> conservative full render.
        assert!(p2.render_damage_rects.is_none());
        tracker.commit(p2.pending_commit);
        assert_eq!(tracker.buffer_age_key(DamageSlotKey::Scanout(1)), 1);
        assert_eq!(tracker.buffer_age_key(DamageSlotKey::HdrRing(2)), 1);
        assert_eq!(tracker.buffer_age_key(DamageSlotKey::HdrRing(1)), 2);

        tracker.invalidate_slot_key(DamageSlotKey::HdrRing(2));
        assert_eq!(tracker.buffer_age_key(DamageSlotKey::Scanout(1)), 1);
        assert_eq!(tracker.buffer_age_key(DamageSlotKey::HdrRing(2)), 0);
    }

    fn build_five_tiled_windows_snapshot(
        global: &OutputSceneGlobalState,
        commits: [u64; 5],
    ) -> OutputSceneSnapshot {
        let windows = [
            (1_u64, PhysicalRect::new(12, 42, 2093, 2106)),
            (2_u64, PhysicalRect::new(2115, 42, 1713, 519)),
            (3_u64, PhysicalRect::new(2115, 571, 1713, 519)),
            (4_u64, PhysicalRect::new(2115, 1100, 1713, 519)),
            (5_u64, PhysicalRect::new(2115, 1629, 1713, 519)),
        ];
        let mut elements = Vec::with_capacity(6);
        for (idx, &(id, content)) in windows.iter().enumerate() {
            let x0 = content.x.saturating_sub(32);
            let y0 = content.y.saturating_sub(24);
            let x1 = (content.right() + 32).min(3840);
            let y1 = (content.bottom() + 40).min(2160);
            let hole = PhysicalRect::new(
                content.x + 27,
                content.y + 27,
                content.width - 54,
                content.height - 54,
            );
            elements.push(TrackedDamageElement {
                key: DamageElementKey::WindowChrome(id),
                visual_bounds: PhysicalRect::new(x0, y0, x1 - x0, y1 - y0),
                content_bounds: Some(content),
                blur_halo_bounds: None,
                chrome_ring_hole: Some(hole),
                state_hash: 100 + id,
                surface_commit: Some(commits[idx]),
                committed_damage: None,
            });
        }
        elements.push(TrackedDamageElement {
            key: DamageElementKey::ShellPanel(1),
            visual_bounds: PhysicalRect::new(0, 0, 3840, 30),
            content_bounds: Some(PhysicalRect::new(0, 0, 3840, 30)),
            blur_halo_bounds: Some(PhysicalRect::new(0, 0, 3840, 71)),
            chrome_ring_hole: None,
            state_hash: 77,
            surface_commit: Some(1),
            committed_damage: None,
        });
        OutputSceneSnapshot {
            global: global.clone(),
            elements,
        }
    }

    #[test]
    fn five_tiled_windows_triple_buffered_focus_sweep_stays_partial_and_bounded() {
        let mut tracker = OutputDamageTracker::new();
        let global = base_global(3840, 2160);
        let mut commits = [1_u64; 5];
        for slot in 1..=3 {
            let plan =
                tracker.plan_frame(slot, build_five_tiled_windows_snapshot(&global, commits));
            tracker.commit(plan.pending_commit);
        }

        let deep_master = PhysicalRect::new(120, 150, 1850, 1850);
        for frame in 0..12_usize {
            let slot = (frame % 3) as u64 + 1;
            for offset in 0..3 {
                commits[(frame + offset) % 5] += 1;
            }
            let plan =
                tracker.plan_frame(slot, build_five_tiled_windows_snapshot(&global, commits));
            let rects = plan
                .render_damage_rects
                .as_ref()
                .expect("multi-window focus sweep must never collapse to full 4K");
            for (i, j) in super::pairs(rects.len()) {
                assert!(!rects[i].intersects(rects[j]));
            }
            assert!(rects.iter().all(|r| !r.intersects(deep_master)));
            let total_px: u64 = rects.iter().map(|r| r.area()).sum();
            assert!(total_px < 2_500_000, "frame {frame}: {total_px} px");
            tracker.commit(plan.pending_commit);
        }
    }
}
