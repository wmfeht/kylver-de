// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    collections::HashMap,
    os::fd::OwnedFd,
    time::{Duration, Instant},
};

use crate::rune_surface::RUNE_SURFACE_PANEL_ID_BIT;
use kylver_core::{OutputId, Rect, Size, WindowId};
use kylver_gpu::{
    AcquireSyncHandle, BlurPassStats, ClientBufferId, DecorationSurfaceId, ExplicitSyncPool,
    OutputTargetEncoding, OutputTransform, ReleaseSyncHandle, ScanoutSlot, SceneCompositorStats,
    SceneTextureKey,
};
use kylver_ssd::RenderMode;
use smithay::{
    backend::renderer::utils::{Buffer as RendererBuffer, CommitCounter},
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{Logical, Point},
};

use crate::{
    backend::damage::{OutputDamageTracker, OutputFrameDamagePlan},
    color_management::{SurfaceColorDescription, SurfaceColorRepresentation},
};

pub const RESIZE_CROSSFADE_DURATION: Duration = Duration::from_millis(120);

pub const CURSOR_WIDTH: i32 = 16;
pub const CURSOR_HEIGHT: i32 = 22;

pub(super) const SOFTWARE_CURSOR_BUFFER_ID: ClientBufferId = ClientBufferId(u64::MAX);

pub(super) const INTERMEDIATE_SCENE_VIEW_ID: u64 = 1;

pub(super) const FROZEN_CAPTURE_VIEW_ID: u64 = 2;

pub(super) const BLUR_INTERMEDIATE_SOURCE_ID: u64 = u64::MAX;

pub(super) const BLUR_HDR_SCENE_SOURCE_ID: u64 = u64::MAX - 1;

// Bit 61 keeps client `ext-background-effect-v1` backdrop keys disjoint from
// `WINDOW_BACKDROP_ID_BIT` (bit 62) and `RUNE_SURFACE_PANEL_ID_BIT` (bit 63).
pub(super) const CLIENT_BACKDROP_ID_BIT: u64 = 1_u64 << 61;

// Bit 62 keeps floating window backdrop keys disjoint from `RUNE_SURFACE_PANEL_ID_BIT` (bit 63).
pub(super) const WINDOW_BACKDROP_ID_BIT: u64 = 1_u64 << 62;

#[must_use]
pub(super) const fn client_backdrop_panel_id(effect_id: u64) -> u64 {
    CLIENT_BACKDROP_ID_BIT | (effect_id & ((1_u64 << 61) - 1))
}

#[must_use]
pub(super) const fn is_client_backdrop_panel_id(panel_id: u64) -> bool {
    (panel_id & (WINDOW_BACKDROP_ID_BIT | RUNE_SURFACE_PANEL_ID_BIT)) == 0
        && (panel_id & CLIENT_BACKDROP_ID_BIT) != 0
}

#[must_use]
pub(super) const fn window_backdrop_panel_id(win_id: WindowId) -> u64 {
    WINDOW_BACKDROP_ID_BIT | win_id.0
}

pub(super) const OVERVIEW_SCRIM_COLOR: [f32; 4] = [0.03, 0.04, 0.06, 0.38];

pub(super) const MODAL_PARENT_SCRIM_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 0.25];

pub(super) const VISUAL_BELL_FLASH_MAX_ALPHA: f32 = 0.08;

pub(super) const DROP_PREVIEW_ALPHA: f32 = 0.22;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageBRenderOptions {
    pub include_cursor: bool,
    pub exclude_capture_ui: bool,
    pub only_window: Option<WindowId>,
    pub target_source_key: Option<(u64, u64)>,
}

impl StageBRenderOptions {
    #[must_use]
    pub const fn display() -> Self {
        Self {
            include_cursor: true,
            exclude_capture_ui: false,
            only_window: None,
            target_source_key: None,
        }
    }
}

impl Default for StageBRenderOptions {
    fn default() -> Self {
        Self::display()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputRenderTargetSpec {
    pub output_id: OutputId,
    pub logical_rect: Rect,
    pub physical_size: (u32, u32),
    pub scale: f32,
    pub transform: OutputTransform,
    pub mirror_source: Option<OutputId>,
    pub color_matrix: Option<[f32; 9]>,
    pub target_encoding: OutputTargetEncoding,
    pub hdr_swap_rb: bool,
}

impl OutputRenderTargetSpec {
    #[must_use]
    pub const fn unscaled(output_id: OutputId, physical_size: (u32, u32)) -> Self {
        Self {
            output_id,
            logical_rect: Rect::new(0.0, 0.0, physical_size.0 as f32, physical_size.1 as f32),
            physical_size,
            scale: 1.0,
            transform: OutputTransform::Normal,
            mirror_source: None,
            color_matrix: None,
            target_encoding: OutputTargetEncoding::SdrSrgb,
            hdr_swap_rb: false,
        }
    }

    #[must_use]
    pub fn effective_scale(&self) -> f32 {
        if self.scale.is_finite() && self.scale > 0.0 {
            self.scale.clamp(0.5, 4.0)
        } else {
            1.0
        }
    }

    #[must_use]
    pub fn effective_logical_size(&self) -> [f32; 2] {
        let has_valid_logical = self.logical_rect.width.is_finite()
            && self.logical_rect.width > 0.0
            && self.logical_rect.height.is_finite()
            && self.logical_rect.height > 0.0;
        if has_valid_logical {
            return [self.logical_rect.width, self.logical_rect.height];
        }
        let scale = self.effective_scale();
        let pw = (self.physical_size.0.max(1) as f32) / scale;
        let ph = (self.physical_size.1.max(1) as f32) / scale;
        if self.transform.swaps_axes() {
            [ph.max(1.0), pw.max(1.0)]
        } else {
            [pw.max(1.0), ph.max(1.0)]
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MirrorLetterboxTransform {
    pub scale: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub dst_rect: Rect,
}

fn sanitize_positive_extent(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

#[must_use]
pub fn compute_mirror_letterbox_viewport(
    source_logical: [f32; 2],
    target_logical: [f32; 2],
) -> MirrorLetterboxTransform {
    let sw = sanitize_positive_extent(source_logical[0], 1.0);
    let sh = sanitize_positive_extent(source_logical[1], 1.0);
    let tw = sanitize_positive_extent(target_logical[0], sw);
    let th = sanitize_positive_extent(target_logical[1], sh);

    let scale = (tw / sw).min(th / sh);
    let dst_w = sw * scale;
    let dst_h = sh * scale;
    let offset_x = ((tw - dst_w) * 0.5).max(0.0);
    let offset_y = ((th - dst_h) * 0.5).max(0.0);

    MirrorLetterboxTransform {
        scale,
        offset_x,
        offset_y,
        dst_rect: Rect::new(offset_x, offset_y, dst_w, dst_h),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StageBFrameReport {
    pub dirty_panels_encoded: usize,
    pub scene_passes_encoded: usize,
    pub blur_stats: BlurPassStats,
    pub compositor_stats: SceneCompositorStats,
    pub active_dmabuf_count: usize,
    pub used_intermediate_blur_target: bool,
    pub submitted_command_buffers: usize,
}

#[derive(Debug, Default)]
pub enum StageBExplicitSyncOutcome {
    #[default]
    NotSignaled,
    SyncFd(OwnedFd),
    AlreadySignaled,
}

pub struct StageBExplicitSyncBatch<'a> {
    pub pool: &'a mut ExplicitSyncPool,
    pub waits: Vec<AcquireSyncHandle>,
    pub signal: Option<ReleaseSyncHandle>,
    pub outcome: &'a mut StageBExplicitSyncOutcome,
}

impl StageBExplicitSyncBatch<'_> {
    pub fn cancel_unsubmitted(&mut self) {
        for handle in self.waits.drain(..) {
            self.pool.cancel_acquire(handle);
        }
        if let Some(handle) = self.signal.take() {
            self.pool.cancel_release(handle);
        }
    }
}

impl Drop for StageBExplicitSyncBatch<'_> {
    fn drop(&mut self) {
        self.cancel_unsubmitted();
    }
}

pub struct StageBDamageHook<'a> {
    pub tracker: &'a OutputDamageTracker,
    pub slot_key: u64,
    pub plan_out: &'a mut Option<OutputFrameDamagePlan>,
}

#[derive(Default)]
pub struct StageBScanoutSubmission<'a> {
    pub contents: Option<&'a mut crate::presentation::FrameContents>,
    pub acquire_slot: Option<&'a ScanoutSlot>,
    pub release_slot: Option<&'a ScanoutSlot>,
    pub explicit_sync: Option<StageBExplicitSyncBatch<'a>>,
    pub damage: Option<StageBDamageHook<'a>>,
}

pub(super) enum StageBSubmitHooks<'a> {
    CommandBuffers {
        pre: Option<Box<wgpu::CommandBuffer>>,
        post: Option<Box<wgpu::CommandBuffer>>,
    },
    Scanout(StageBScanoutSubmission<'a>),
}

#[derive(Debug, Clone)]
pub struct ResolvedSurfaceBuffer {
    pub texture_key: SceneTextureKey,
    pub buffer_id: Option<ClientBufferId>,
    pub buffer_size: (u32, u32),
    pub surface_size: (i32, i32),
    pub src_uv: Rect,
    pub commit: Option<CommitCounter>,
    pub is_dmabuf: bool,
    pub dmabuf_format: Option<(u32, u64)>,
    pub buffer_transform: OutputTransform,
    pub is_opaque: bool,
    pub(super) single_pixel_u32: Option<[u32; 4]>,
    pub(super) held_buffer: Option<RendererBuffer>,
}

#[derive(Debug, Default)]
pub struct SyncedSurfaceBuffers {
    pub surfaces: HashMap<ObjectId, ResolvedSurfaceBuffer>,
    pub active_dmabuf_ids: Vec<ClientBufferId>,
}

impl SyncedSurfaceBuffers {
    #[must_use]
    pub fn get(&self, surface: &WlSurface) -> Option<&ResolvedSurfaceBuffer> {
        self.surfaces.get(&surface.id())
    }
}

#[derive(Debug, Clone)]
pub(super) struct StageBWindowSnapshot {
    pub(super) commit: Option<CommitCounter>,
    pub(super) committed_size: Size,
    pub(super) texture_key: SceneTextureKey,
    pub(super) surface_size: (i32, i32),
    pub(super) src_uv: Rect,
    pub(super) geo_offset: Point<i32, Logical>,
    pub(super) color_desc: Option<SurfaceColorDescription>,
    pub(super) color_repr: SurfaceColorRepresentation,
    pub(super) is_10bit_buffer: bool,
    pub(super) held_buffer: Option<RendererBuffer>,
}

#[derive(Debug, Clone)]
pub(super) struct StageBResizeCrossfade {
    pub(super) old_texture_key: SceneTextureKey,
    pub(super) old_surface_size: (i32, i32),
    pub(super) old_src_uv: Rect,
    pub(super) old_geo_offset: Point<i32, Logical>,
    pub(super) old_color_desc: Option<SurfaceColorDescription>,
    pub(super) old_color_repr: SurfaceColorRepresentation,
    pub(super) old_is_10bit_buffer: bool,
    pub(super) _held_buffer: Option<RendererBuffer>,
    pub(super) started_at: Instant,
    pub(super) duration: Duration,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ActiveCrossfadeDraw {
    pub(super) texture_key: SceneTextureKey,
    pub(super) surface_size: (i32, i32),
    pub(super) src_uv: Rect,
    pub(super) geo_offset: Point<i32, Logical>,
    pub(super) color_desc: Option<SurfaceColorDescription>,
    pub(super) color_repr: SurfaceColorRepresentation,
    pub(super) is_10bit_buffer: bool,
    pub(super) alpha: f32,
}

#[derive(Debug, Clone)]
pub(super) struct PendingSsdDraw {
    pub(super) window_id: WindowId,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) content_revision: u64,
    pub(super) draw_border: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WindowDecorationPlan {
    pub(super) client_radii: [f32; 4],
    pub(super) underlay_hole_inset: Option<f32>,
    pub(super) underlay: Option<(DecorationSurfaceId, RenderMode, u32, u32)>,
    pub(super) overlay: Option<(DecorationSurfaceId, RenderMode, u32, u32)>,
    pub(super) label: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) label_icon_view: Option<(u64, u32, u32)>,
    pub(super) tab_indicator: Option<(DecorationSurfaceId, i32, i32, u32, u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OverviewSectionRenderPlan {
    pub(super) header: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) empty_hint: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OverviewCardRenderPlan {
    pub(super) frame: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) ghost_icon_view: Option<(u64, u32, u32)>,
    pub(super) label: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) label_icon_view: Option<(u64, u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DecorationSyncKey {
    pub(super) ctx_gen: u64,
    pub(super) ssd_revision: u64,
    pub(super) geometry_revision: u64,
    pub(super) metadata_revision: u64,
    pub(super) theme_rev: u64,
    pub(super) animations_enabled: bool,
    pub(super) out_w: u32,
    pub(super) out_h: u32,
    pub(super) outputs_hash: u64,
    pub(super) live_window_count: usize,
    pub(super) overview_active: bool,
    pub(super) overview_selected_hash: u64,
    pub(super) overview_hovered_hash: u64,
    pub(super) overview_reveal_action: u8,
    pub(super) overview_selection_notice_hash: u64,
    pub(super) overview_stash_restore_hash: u64,
    pub(super) overview_shortcuts_hash: u64,
    pub(super) overview_workspace: u32,
    pub(super) overview_origin_workspace: u32,
    pub(super) overview_filter_hash: u64,
    pub(super) overview_matched_count: usize,
    pub(super) overview_ghost_count: usize,
    pub(super) overview_total_count: usize,
    pub(super) overview_stash_count: usize,
    pub(super) overview_stash_flags: u8,
    pub(super) overview_sections_hash: u64,
    pub(super) overview_cards_hash: u64,
    pub(super) overview_scroll_x_bits: u32,
    pub(super) overview_scroll_y_bits: u32,
}
