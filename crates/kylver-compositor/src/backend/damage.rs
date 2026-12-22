// SPDX-License-Identifier: MIT

//! Pure, deterministic per-output damage accumulation, swapchain buffer-age ring history,
//! output-transform projection, and Linux DRM `drm_mode_rect` serialization.
//!
//! Computes both:
//! - **`scanout_damage_clips`** (for atomic KMS `FB_DAMAGE_CLIPS`, enabling Panel Self-Refresh
//!   / PSR power savings by forwarding only the current frame's physical framebuffer damage
//!   relative to what is currently displayed on screen), and
//! - **`render_damage_rects`** (for GPU scissor-clipped partial compositing, accounting for each
//!   swapchain slot's exact `buffer_age` by unioning the last `buffer_age` frames' damage so no
//!   stale pixels or ghosting artifacts can ever appear).
//!
//! All logic in this module is 100% safe, Smithay-free Rust (zero `unsafe`) so it can be
//! exhaustively verified without physical DRM/KMS hardware.

mod scene;

use std::collections::{HashMap, VecDeque};

use kylver_core::Rect;
use kylver_gpu::{OutputTransform, PhysicalRect, logical_rect_to_physical_transformed};

/// Default bounded ring-buffer depth for past per-frame damage sets (covers up to 8-buffered
/// swapchains while keeping memory and union work strictly `O(1)`).
pub const MAX_DAMAGE_HISTORY: usize = 8;

/// Maximum number of pairwise-disjoint physical rectangles emitted per frame for KMS
/// `FB_DAMAGE_CLIPS` and GPU scissor-clipped partial compositing.
pub const MAX_DAMAGE_CLIPS: usize = 16;

/// Linux DRM/KMS `drm_mode_rect` UAPI layout (`<drm/drm_mode.h>`): inclusive top-left `(x1, y1)`
/// and exclusive bottom-right `(x2, y2)` in framebuffer pixel coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DrmModeRect {
    /// Inclusive left X coordinate in framebuffer pixels.
    pub x1: i32,
    /// Inclusive top Y coordinate in framebuffer pixels.
    pub y1: i32,
    /// Exclusive right X coordinate in framebuffer pixels (`x2 > x1`).
    pub x2: i32,
    /// Exclusive bottom Y coordinate in framebuffer pixels (`y2 > y1`).
    pub y2: i32,
}

impl DrmModeRect {
    /// Converts a non-empty [`PhysicalRect`] into a kernel-valid [`DrmModeRect`].
    ///
    /// Returns `None` if `rect` is empty or its edges exceed `i32::MAX`.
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

    /// Serializes this rectangle into its exact 16-byte native-endian kernel `drm_mode_rect`
    /// binary representation without `unsafe`.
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

/// Converts a slice of physical damage rectangles into kernel [`DrmModeRect`] values, skipping
/// empty or out-of-range entries.
#[must_use]
pub fn drm_mode_rects_from_physical(rects: &[PhysicalRect]) -> Vec<DrmModeRect> {
    rects
        .iter()
        .filter_map(|&r| DrmModeRect::from_physical_rect(r))
        .collect()
}

/// Encodes physical damage rectangles into a contiguous native-endian `drm_mode_rect[]` byte
/// buffer suitable for a KMS `FB_DAMAGE_CLIPS` property blob (`16 * N` bytes, zero `unsafe`).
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

/// Projects an output-local logical rectangle into a clamped physical framebuffer [`PhysicalRect`]
/// across all 8 Wayland `wl_output::Transform` orientations and arbitrary fractional scales.
///
/// Rounds outward (`floor` on min edges, `ceil` on max edges) and optionally expands by
/// `expand_px` physical pixels on each side (e.g. `1` pixel for bilinear/AA boundary safety under
/// fractional scaling) before clamping strictly to `[0..phys_size.0) × [0..phys_size.1)`.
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

/// Projects a buffer-coordinate client damage rectangle `(bx, by, bw, bh)` (as returned by
/// `wl_surface.damage_buffer` / Smithay's `RendererSurfaceState::damage_since`) through the
/// surface's `buffer_transform` and normalized `wp_viewport` `src_uv` crop into output-local
/// logical coordinates inside `dst_rect`.
///
/// Returns `None` when the damage rectangle falls completely outside `src_uv` or when any input
/// dimension is degenerate.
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

/// Accumulated damage for a single frame (either full output or a bounded list of pairwise-disjoint
/// physical rectangles).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameDamage {
    /// Entire output framebuffer is damaged.
    Full,
    /// Pairwise-disjoint physical rectangles clamped inside `[0..output_width) × [0..output_height)`.
    /// An empty `Vec` represents zero damaged pixels.
    Rects(Vec<PhysicalRect>),
}

impl FrameDamage {
    /// Returns `true` when this damage represents a full-output invalidation.
    #[must_use]
    pub const fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }

    /// Returns `true` when this damage contains zero damaged pixels.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Rects(rects) if rects.is_empty())
    }

    /// Returns the slice of physical rectangles when partial, or `None` when [`Self::Full`].
    #[must_use]
    pub fn as_rects(&self) -> Option<&[PhysicalRect]> {
        match self {
            Self::Full => None,
            Self::Rects(rects) => Some(rects.as_slice()),
        }
    }

    /// Returns `true` if this damage intersects `rect`.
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

/// Clamps `rects` to `[0..output_width) × [0..output_height)`, merges overlapping/adjacent
/// rectangles into pairwise-disjoint regions, greedily caps the list to `<= max_clips` by merging
/// minimum-area-overhead pairs, and collapses to [`FrameDamage::Full`] if the full output is
/// covered.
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
    if merge_overlaps_in_place(&mut work, size) {
        return FrameDamage::Full;
    }

    if reduce_to_cap(&mut work, size, cap) {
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

fn reduce_to_cap(work: &mut Vec<PhysicalRect>, size: (u32, u32), cap: usize) -> bool {
    while work.len() > cap {
        let pair = cheapest_pair(work);
        if merge_pair(work, pair, size) || merge_overlaps_in_place(work, size) {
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

fn cheapest_pair(rects: &[PhysicalRect]) -> (usize, usize) {
    pairs(rects.len())
        .min_by_key(|&(i, j)| {
            let (a, b) = (rects[i], rects[j]);
            a.union(b)
                .area()
                .saturating_sub(a.area().saturating_add(b.area()))
        })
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

/// Returns true instead of mutating the list when the union covers the output.
fn merge_pair(rects: &mut Vec<PhysicalRect>, (i, j): (usize, usize), size: (u32, u32)) -> bool {
    let combined = rects[i].union(rects[j]);
    if combined.covers_output(size.0, size.1) {
        return true;
    }
    rects[i] = combined;
    let _ = rects.swap_remove(j);
    false
}

fn merge_overlaps_in_place(rects: &mut Vec<PhysicalRect>, size: (u32, u32)) -> bool {
    while let Some(pair) = pairs(rects.len()).find(|&(i, j)| mergeable(rects[i], rects[j])) {
        if merge_pair(rects, pair, size) {
            return true;
        }
    }
    false
}

/// Stable identifier distinguishing visual elements inside an [`OutputSceneSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DamageElementKey {
    /// Window chrome/container (SSD, Luau decorations, grow-pads, modal scrim).
    WindowChrome(u64),
    /// A mapped client `wl_surface` (toplevel or subsurface) belonging to a window.
    WindowSurface {
        /// Owning managed `WindowId` raw value.
        window_id: u64,
        /// Stable hash identifying the `wl_surface` object ID.
        surface_hash: u64,
    },
    /// An `xdg_popup` surface tree node.
    PopupSurface(u64),
    /// An XWayland override-redirect surface tree node.
    OverrideRedirectSurface(u64),
    /// An input-method (`zwp_input_method_v2`) candidate popup surface node.
    ImePopupSurface(u64),
    /// A `kylver-shell` panel (`PanelId` raw value).
    ShellPanel(u64),
    /// A drag-and-drop preview icon surface node.
    DndIconSurface(u64),
    /// A client-provided pointer cursor `wl_surface` (or subsurface) node.
    ClientCursorSurface(u64),
    /// Compositor-drawn software pointer cursor.
    SoftwareCursor,
}

/// One visible element captured in z-order for per-output frame-to-frame damage differencing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedDamageElement {
    /// Stable element identity used to detect additions, removals, moves, and z-order changes.
    pub key: DamageElementKey,
    /// Full visual bounding box in physical pixels (including SSD chrome, decorations, shadows).
    pub visual_bounds: PhysicalRect,
    /// Optional client content bounding box in physical pixels (for clamping sub-surface damage).
    pub content_bounds: Option<PhysicalRect>,
    /// Optional frosted-glass backdrop blur/shadow halo bounds in physical pixels.
    ///
    /// Whenever frame damage intersects `blur_halo_bounds`, the panel's full `visual_bounds` is
    /// added to scanout damage and GPU rendering conservatively falls back to a full-frame pass
    /// so `BackdropBlurPipeline` never suffers partial-blur edge halos or double-blending.
    pub blur_halo_bounds: Option<PhysicalRect>,
    /// Fingerprint of non-content visual attributes (opacity, scale, rotation, corner radius,
    /// SSD/decoration revision, panel frame sequence, texture key/generation, modal scrim, etc.).
    pub state_hash: u64,
    /// Optional monotonic Wayland surface commit counter (`CommitCounter`) for client surfaces.
    pub surface_commit: Option<u64>,
    /// Optional projected physical-space sub-surface damage rectangles since the previous frame's
    /// `surface_commit`. When `None` and `surface_commit` changed, `visual_bounds` is damaged.
    pub committed_damage: Option<Vec<PhysicalRect>>,
}

/// Global per-output visual state compared across consecutive frames.
///
/// Any change to these fields (or `force_full_frame == true`) conservatively invalidates the
/// entire output for that frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSceneGlobalState {
    /// Physical output framebuffer dimensions `(width, height)`.
    pub physical_size: (u32, u32),
    /// Output scale in 1/120th units (`scale_120`).
    pub scale_120: u32,
    /// Active output transform (`OutputTransform` quarter-turns / flip bits).
    pub transform: u8,
    /// Optional mirrored source output raw ID.
    pub mirror_of: Option<u64>,
    /// Active theme + decoration registry revision.
    pub theme_revision: u64,
    /// Active decoded wallpaper slot generations (`[slot0, slot1]`).
    pub wallpaper_generations: [Option<u64>; 2],
    /// Active workspace number displayed on this output.
    pub active_workspace: u32,
    /// Whether fullscreen mode is active on this output.
    pub has_fullscreen: bool,
    pub broker_badge_y_bits: Option<u32>,
    /// Bit-exact software CTM matrix when active (`None` when hardware CTM or identity).
    pub shader_ctm_bits: Option<[u32; 9]>,
    /// Conservative full-frame override set whenever overview, workspace slide, spring animations,
    /// resize crossfades, wallpaper animation, drop preview, visual bell, session lock, capture
    /// freeze, intermediate render target, or single-window isolation is active.
    pub force_full_frame: bool,
}

/// Complete z-ordered visual snapshot of one output for one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputSceneSnapshot {
    /// Global output and scene-level state.
    pub global: OutputSceneGlobalState,
    /// Visible elements in back-to-front z-order.
    pub elements: Vec<TrackedDamageElement>,
}

/// Uncommitted per-frame damage update returned by [`OutputDamageTracker::plan_frame`].
///
/// Callers MUST pass this token to [`OutputDamageTracker::commit`] only after both GPU rendering
/// and KMS presentation succeed, ensuring failed commits or `EBUSY` retries never corrupt swapchain
/// buffer ages or scanout history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDamageCommit {
    slot_key: u64,
    current_frame_damage: FrameDamage,
    snapshot: OutputSceneSnapshot,
}

/// Computed damage plan for one composited output frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFrameDamagePlan {
    /// Age of the acquired swapchain buffer slot (`0` = unknown/new, `1` = previous frame,
    /// `2` = double-buffered, `3` = triple-buffered, etc.).
    pub buffer_age: u32,
    /// Current frame's damage relative to the immediately preceding frame.
    pub current_frame_damage: FrameDamage,
    /// Physical rectangles to attach to atomic KMS `FB_DAMAGE_CLIPS`, or `None` to signal a
    /// full-framebuffer KMS update (`FB_DAMAGE_CLIPS = 0`).
    pub scanout_damage_clips: Option<Vec<PhysicalRect>>,
    /// Physical scissor rectangles for GPU partial compositing (`LoadOp::Load` +
    /// `set_scissor_rect`), or `None` when a full-frame `LoadOp::Clear` redraw is required.
    pub render_damage_rects: Option<Vec<PhysicalRect>>,
    /// Deferred commit token to apply via [`OutputDamageTracker::commit`] once presentation
    /// succeeds.
    pub pending_commit: PendingDamageCommit,
}

/// Pure per-output damage accumulator and swapchain buffer-age ring tracker.
#[derive(Debug, Clone)]
pub struct OutputDamageTracker {
    max_history: usize,
    max_clips: usize,
    history: VecDeque<FrameDamage>,
    slot_ages: HashMap<u64, u32>,
    prev_snapshot: Option<OutputSceneSnapshot>,
    scanout_synced: bool,
}

impl Default for OutputDamageTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputDamageTracker {
    /// Creates a new [`OutputDamageTracker`] with [`MAX_DAMAGE_HISTORY`] ring depth and
    /// [`MAX_DAMAGE_CLIPS`] maximum disjoint clips.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(MAX_DAMAGE_HISTORY, MAX_DAMAGE_CLIPS)
    }

    /// Creates a new [`OutputDamageTracker`] with explicit history ring capacity and maximum clip
    /// count (both clamped to at least `1`).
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

    /// Returns the current buffer age of `slot_key` (`0` when unknown/new/invalidated).
    #[must_use]
    pub fn buffer_age(&self, slot_key: u64) -> u32 {
        self.slot_ages.get(&slot_key).copied().unwrap_or(0)
    }

    /// Returns the surface commit counter recorded on the previous committed frame for `key`,
    /// allowing callers to query incremental surface damage since that exact commit on this output.
    #[must_use]
    pub fn prev_surface_commit(&self, key: DamageElementKey) -> Option<u64> {
        let prev = self.prev_snapshot.as_ref()?;
        prev.elements
            .iter()
            .find(|e| e.key == key)
            .and_then(|e| e.surface_commit)
    }

    /// Returns `true` once at least one composited frame has been committed since initialization
    /// or the last [`Self::invalidate_full`].
    #[must_use]
    pub const fn is_scanout_synced(&self) -> bool {
        self.scanout_synced
    }

    /// Returns the number of past per-frame damage entries currently stored in the ring buffer.
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Resets all swapchain slot buffer ages, damage history, previous scene snapshot, and scanout
    /// sync state so the next frame performs a full-output redraw and clears KMS `FB_DAMAGE_CLIPS`
    /// to `0`.
    ///
    /// Must be called on modeset, resolution/scale/transform/mirror change, DPMS off/on, VT
    /// `PauseSession`/`ActivateSession`, `GPU_LOST`, Direct Scanout transitions, CPU fallback,
    /// and unrecovered commit errors.
    pub fn invalidate_full(&mut self) {
        self.history.clear();
        self.slot_ages.clear();
        self.prev_snapshot = None;
        self.scanout_synced = false;
    }

    /// Invalidates the buffer age of a single swapchain slot (e.g. when a slot is re-imported or
    /// its GPU render failed).
    pub fn invalidate_slot(&mut self, slot_key: u64) {
        let _ = self.slot_ages.remove(&slot_key);
    }

    /// Resets all tracked swapchain slot ages without dropping the scanout snapshot (e.g. when
    /// swapchain buffers are reallocated while keeping output geometry unchanged).
    pub fn reset_buffer_ages(&mut self) {
        self.slot_ages.clear();
    }

    /// Computes the [`OutputFrameDamagePlan`] for `snapshot` rendered into `slot_key` without
    /// mutating committed tracker state.
    #[must_use]
    pub fn plan_frame(
        &self,
        slot_key: u64,
        snapshot: OutputSceneSnapshot,
    ) -> OutputFrameDamagePlan {
        let size = snapshot.global.physical_size;
        let current_frame_damage = self.diff_current_frame(&snapshot);

        // Scanout KMS `FB_DAMAGE_CLIPS`: current frame's damage relative to the frame currently
        // scanning out on screen. When unsynced, full-frame, or empty, pass `None` so KMS resets
        // `FB_DAMAGE_CLIPS` cleanly to `0`.
        let scanout_damage_clips = if !self.scanout_synced {
            None
        } else {
            match &current_frame_damage {
                FrameDamage::Full => None,
                FrameDamage::Rects(rects) if rects.is_empty() => None,
                FrameDamage::Rects(rects) => Some(rects.clone()),
            }
        };

        // Render GPU damage: union of the last `buffer_age` frames (`age - 1` past frames plus
        // current frame) so every pixel stale in `slot_key` is re-rendered cleanly.
        let buffer_age = self.buffer_age(slot_key);
        let mut render_damage = self.compute_render_damage(buffer_age, &current_frame_damage, size);

        // Conservative frosted-glass guard: if render damage intersects any visible panel's blur
        // or shadow halo, fall back to a full-frame GPU pass so `BackdropBlurPipeline` never
        // samples stale pixels or produces edge halos (while `scanout_damage_clips` still carries
        // the exact bounded panel-expanded clips to KMS `FB_DAMAGE_CLIPS`!).
        if let FrameDamage::Rects(ref rects) = render_damage {
            let hits_blur_halo = snapshot.elements.iter().any(|elem| {
                elem.blur_halo_bounds
                    .is_some_and(|halo| rects.iter().any(|r| r.intersects(halo)))
            });
            if hits_blur_halo {
                render_damage = FrameDamage::Full;
            }
        }

        let render_damage_rects = match render_damage {
            FrameDamage::Full => None,
            FrameDamage::Rects(rects) => Some(rects),
        };

        OutputFrameDamagePlan {
            buffer_age,
            current_frame_damage: current_frame_damage.clone(),
            scanout_damage_clips,
            render_damage_rects,
            pending_commit: PendingDamageCommit {
                slot_key,
                current_frame_damage,
                snapshot,
            },
        }
    }

    /// Commits a previously planned frame after both GPU rendering and KMS submission succeeded.
    ///
    /// Advances the bounded damage history ring, increments the age of all other swapchain slots,
    /// sets `pending.slot_key`'s age to `1`, records `pending.snapshot` as the new baseline, and
    /// marks scanout as synchronized.
    pub fn commit(&mut self, pending: PendingDamageCommit) {
        if self.history.len() == self.max_history {
            let _ = self.history.pop_front();
        }
        self.history.push_back(pending.current_frame_damage);

        for (&key, age) in &mut self.slot_ages {
            if key != pending.slot_key {
                *age = age.saturating_add(1);
            }
        }
        self.slot_ages.insert(pending.slot_key, 1);
        self.prev_snapshot = Some(pending.snapshot);
        self.scanout_synced = true;
    }

    fn diff_current_frame(&self, current: &OutputSceneSnapshot) -> FrameDamage {
        let size = current.global.physical_size;
        if empty_size(size) || current.global.force_full_frame {
            return FrameDamage::Full;
        }
        let Some(prev) = self.prev_snapshot.as_ref() else {
            return FrameDamage::Full;
        };
        if prev.global != current.global {
            return FrameDamage::Full;
        }

        let Some(rects) = scene::changed_regions(prev, current) else {
            return FrameDamage::Full;
        };
        if rects.is_empty() {
            return FrameDamage::Rects(Vec::new());
        }
        coalesce_damage_rects(&rects, size.0, size.1, self.max_clips)
    }

    fn compute_render_damage(
        &self,
        buffer_age: u32,
        current_frame_damage: &FrameDamage,
        size: (u32, u32),
    ) -> FrameDamage {
        if buffer_age == 0 || current_frame_damage.is_full() {
            return FrameDamage::Full;
        }
        if usize::try_from(buffer_age).unwrap_or(usize::MAX) > self.max_history {
            return FrameDamage::Full;
        }
        if buffer_age == 1 {
            return current_frame_damage.clone();
        }
        let needed_past = usize::try_from(buffer_age - 1).unwrap_or(usize::MAX);
        if needed_past > self.history.len() {
            return FrameDamage::Full;
        }

        self.union_history(current_frame_damage, needed_past, size)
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
            match past {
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
            broker_badge_y_bits: None,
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
        let p2 = tracker.plan_frame(1, make_snap(2, Some(vec![disjoint])));
        assert_eq!(p2.scanout_damage_clips, Some(vec![disjoint]));
        assert_eq!(p2.render_damage_rects, Some(vec![disjoint]));
        tracker.commit(p2.pending_commit);

        // Damage intersecting blur halo (y = 48..80 overlaps halo y = 0..60):
        // - Scanout damage expands to include the entire frosted bar + halo!
        // - GPU render conservatively falls back to full-frame (`None`) so backdrop blur stays artifact-free!
        let near_bar = PhysicalRect::new(100, 48, 200, 32);
        let p3 = tracker.plan_frame(1, make_snap(3, Some(vec![near_bar])));
        let scanout = p3
            .scanout_damage_clips
            .as_ref()
            .expect("expanded partial scanout clips");
        assert!(scanout.iter().any(|r| r.contains(bar_bounds)));
        assert!(scanout.iter().any(|r| r.contains(near_bar)));
        assert_eq!(p3.render_damage_rects, None);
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
}
