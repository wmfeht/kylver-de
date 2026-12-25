// SPDX-License-Identifier: MIT

//! Server-side `kylver_rune_surface_v1` Wayland protocol implementation for unprivileged
//! GPU-free standalone Wayland `xdg_toplevel` applications rendering via double-buffered
//! `memfd` Rune rings.

mod commits;
mod registry;

pub(crate) use commits::coalesce_pending_commit;
use std::{
    collections::{BTreeMap, HashMap},
    os::fd::OwnedFd,
};

use kylver_core::Size;
use kylver_gpu::PanelId;
use kylver_protocol::{
    shm_ring::{
        FrameCommitMeta, INSTANCE_BYTE_SIZE, MAX_IMAGE_REGION_BYTES, PanelGlassSpec,
        RING_HEADER_SIZE, RING_SLOTS, RingLayout, SLOT_ALIGNMENT, ShmRingReader,
    },
    wayland::server::{
        kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
        kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
    },
};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, ObjectId},
    protocol::wl_surface::WlSurface,
};
use tracing::{debug, warn};

use crate::state::{KylverState, resolve_committed_surface_size};

/// High-bit tag applied to [`PanelId`]s allocated for `kylver_rune_surface_v1` attachments so
/// they live in a disjoint namespace from `kylver_shell_panel_v1` [`PanelId`]s inside
/// `MemfdPanelHost` and `SceneRenderState`.
pub const RUNE_SURFACE_PANEL_ID_BIT: u64 = 1_u64 << 63;

/// Maximum logical width or height (in pixels) accepted by `kylver_rune_surface_v1.commit_frame`
/// (within GPU texture limits and `i32::MAX`).
pub const MAX_RUNE_SURFACE_DIMENSION: u32 = 8192;

/// Maximum Rune instance slots per ring buffer accepted from unprivileged
/// `kylver_rune_surface_v1` clients.
pub const MAX_RUNE_RING_INSTANCES: u32 = 65_536;

/// Maximum R8 glyph atlas width (in texels) accepted from unprivileged
/// `kylver_rune_surface_v1` clients.
pub const MAX_RUNE_ATLAS_WIDTH: u32 = 4096;

/// Maximum R8 glyph atlas height (in texels) accepted from unprivileged
/// `kylver_rune_surface_v1` clients.
pub const MAX_RUNE_ATLAS_HEIGHT: u32 = 4096;

/// Maximum aligned per-slot byte stride for a valid v2 `ShmRing` under the unprivileged
/// instance, `R8` glyph atlas, and RGBA8 image region caps.
const MAX_RUNE_SLOT_RAW_BYTES: usize = (MAX_RUNE_RING_INSTANCES as usize) * INSTANCE_BYTE_SIZE
    + (MAX_RUNE_ATLAS_WIDTH as usize) * (MAX_RUNE_ATLAS_HEIGHT as usize)
    + (MAX_IMAGE_REGION_BYTES as usize);

const MAX_RUNE_SLOT_STRIDE_BYTES: usize =
    MAX_RUNE_SLOT_RAW_BYTES.div_ceil(SLOT_ALIGNMENT) * SLOT_ALIGNMENT;

/// Maximum `memfd` ring backing store size accepted from unprivileged `kylver_rune_surface_v1`
/// clients, aligned with `kylver-protocol` v2 `ShmRing` maximums (`RingHeader` + `RING_SLOTS` ×
/// aligned `(instances + R8 glyph atlas + MAX_IMAGE_REGION_BYTES)`).
pub const MAX_RUNE_RING_BYTE_SIZE: usize =
    RING_HEADER_SIZE + RING_SLOTS * MAX_RUNE_SLOT_STRIDE_BYTES;

/// Server-side state tracked for a single `kylver_rune_surface_v1` attachment bound to a
/// `wl_surface`.
pub struct RuneSurfaceRecord {
    /// Disjoint compositor-assigned numeric identifier (used as `MemfdPanelHost` key).
    pub id: PanelId,
    /// Stable unique host key passed to `MemfdPanelHost::register_panel`.
    pub panel_key: String,
    /// Target Wayland `wl_surface` (typically owned by an `xdg_toplevel` window).
    pub surface: WlSurface,
    /// Object ID of [`Self::surface`].
    pub surface_id: ObjectId,
    /// Protocol resource handle for emitting `frame_done`.
    pub resource: KylverRuneSurfaceV1,
    /// Owning Wayland client ID.
    pub client_id: ClientId,
    /// Latest logical width in pixels reported via `commit_frame`.
    pub logical_width: u32,
    /// Latest logical height in pixels reported via `commit_frame`.
    pub logical_height: u32,
    /// Validated ring layout of the currently attached `memfd` ring, if any.
    pub ring_layout: Option<RingLayout>,
    /// Duplicated `memfd` handle + byte length retained so `MemfdPanelHost` can cleanly fall back
    /// from DMA-BUF to `Offscreen` pixel rendering and re-attach rings at runtime.
    pub ring_fd: Option<(OwnedFd, usize)>,
    /// Newly attached `ShmRingReader` awaiting handoff to `MemfdPanelHost`.
    pub pending_ring: Option<ShmRingReader>,
    /// Latest `commit_frame` awaiting consumption by `MemfdPanelHost` in GPU-backed backends.
    pub pending_commit: Option<FrameCommitMeta>,
    /// Superseded unconsumed commits whose incremental dirty `R8` glyph atlas rows still reside in
    /// untouched ring slots and must be synced into `MemfdPanelHost`'s `MirrorAtlas` ahead of
    /// [`Self::pending_commit`].
    pub superseded_atlas_commits: Vec<FrameCommitMeta>,
    /// Frosted-glass backdrop blur and opacity metadata from the latest commit.
    pub last_glass: PanelGlassSpec,
    /// Whether the surface requested another animation frame on its latest commit.
    pub wants_next_frame: bool,
    /// Sequence number of the last acknowledged frame.
    pub last_frame_seq: Option<u32>,
    /// Render scale (1/120ths) declared by `set_render_scale`, if the client sent one.
    pub render_scale_120: Option<u32>,
}

impl RuneSurfaceRecord {
    /// Returns the logical surface size reported by the latest valid `commit_frame`, if both
    /// dimensions are positive and fit within `i32`.
    #[must_use]
    pub fn logical_size(&self) -> Option<Size> {
        if self.logical_width == 0 || self.logical_height == 0 {
            return None;
        }
        let width = i32::try_from(self.logical_width).ok()?;
        let height = i32::try_from(self.logical_height).ok()?;
        Some(Size::new(width, height))
    }

    /// The scale (in 1/120ths) the client renders its Rune instances at: the one it declared
    /// with `set_render_scale`, else the `wp_fractional_scale_v1` preferred scale last sent for
    /// the surface, else `120`.
    #[must_use]
    pub fn render_scale_120(&self) -> u32 {
        if let Some(scale) = self.render_scale_120 {
            return scale;
        }
        if !self.surface.is_alive() {
            return 120;
        }
        let scale = smithay::wayland::compositor::with_states(&self.surface, |states| {
            smithay::wayland::fractional_scale::with_fractional_scale(states, |fs| {
                fs.preferred_scale()
            })
        });
        scale
            .filter(|s| s.is_finite() && *s > 0.0)
            .map_or(120, |s| (s * 120.0).round().clamp(60.0, 1200.0) as u32)
    }

    /// Re-opens a fresh [`ShmRingReader`] from the retained `memfd` descriptor (used when
    /// `MemfdPanelHost` switches to `Offscreen` RGBA8 fallback after a runtime DMA-BUF import
    /// failure).
    #[must_use]
    pub fn reopen_ring_reader(&self) -> Option<ShmRingReader> {
        let (fd, byte_size) = self.ring_fd.as_ref()?;
        let cloned = fd.try_clone().ok()?;
        ShmRingReader::from_fd(cloned, *byte_size).ok()
    }
}

/// Compositor-side state for the unprivileged `kylver_rune_surface_v1` protocol.
pub struct RuneSurfaceState {
    next_seq: u64,
    managers: Vec<(ClientId, KylverRuneSurfaceManagerV1)>,
    surfaces: HashMap<ObjectId, RuneSurfaceRecord>,
    panel_to_surface: BTreeMap<PanelId, ObjectId>,
    removed_panel_ids: Vec<PanelId>,
    pub(crate) pending_frame_dones: Vec<(PanelId, u32, u32)>,
    atlas_resync_needed: bool,
}

/// Per-resource user data attached to each `kylver_rune_surface_v1` protocol object.
#[derive(Debug, Clone)]
pub struct RuneSurfaceResourceData {
    surface_id: ObjectId,
    panel_id: PanelId,
}

impl GlobalDispatch<KylverRuneSurfaceManagerV1, ()> for KylverState {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        client: &Client,
        resource: New<KylverRuneSurfaceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let client_id = client.id();
        debug!(?client_id, "client bound kylver_rune_surface_manager_v1");
        state.rune_surfaces.register_manager(client_id, manager);
    }

    fn can_view(_client: Client, _global_data: &()) -> bool {
        // Strictly unprivileged protocol with zero compositor control verbs; visible to all
        // Wayland clients.
        true
    }
}

impl Dispatch<KylverRuneSurfaceManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &KylverRuneSurfaceManagerV1,
        request: kylver_rune_surface_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_rune_surface_manager_v1::Request::AttachSurface { id, surface } => {
                let _ = state.rune_surfaces.prune_dead_surfaces();
                let surface_id = surface.id();
                if state.rune_surfaces.surface(&surface_id).is_some() {
                    let _ = data_init.init(
                        id,
                        RuneSurfaceResourceData {
                            surface_id,
                            panel_id: PanelId(0),
                        },
                    );
                    resource.post_error(
                        kylver_rune_surface_manager_v1::Error::AlreadyAttached,
                        "wl_surface already has a kylver_rune_surface_v1 attached",
                    );
                    return;
                }

                let panel_id = state.rune_surfaces.allocate_panel_id();
                let surface_resource = data_init.init(
                    id,
                    RuneSurfaceResourceData {
                        surface_id: surface_id.clone(),
                        panel_id,
                    },
                );
                let panel_key = format!("rune-surface:{:#x}", panel_id.0);
                let record = RuneSurfaceRecord {
                    id: panel_id,
                    panel_key,
                    surface,
                    surface_id,
                    resource: surface_resource,
                    client_id: client.id(),
                    logical_width: 0,
                    logical_height: 0,
                    ring_layout: None,
                    ring_fd: None,
                    pending_ring: None,
                    pending_commit: None,
                    superseded_atlas_commits: Vec::new(),
                    last_glass: PanelGlassSpec::default(),
                    wants_next_frame: false,
                    last_frame_seq: None,
                    render_scale_120: None,
                };
                state.rune_surfaces.insert_surface(record);
                state.needs_redraw = true;
                debug!(
                    panel = %panel_id,
                    client_id = ?client.id(),
                    "attached kylver_rune_surface_v1 to wl_surface"
                );
            }
            kylver_rune_surface_manager_v1::Request::Destroy => {
                state.rune_surfaces.remove_manager(resource);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &KylverRuneSurfaceManagerV1,
        _data: &(),
    ) {
        state.rune_surfaces.remove_manager(resource);
    }
}

impl Dispatch<KylverRuneSurfaceV1, RuneSurfaceResourceData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverRuneSurfaceV1,
        request: kylver_rune_surface_v1::Request,
        data: &RuneSurfaceResourceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let target = SurfaceTarget { data, resource };
        match request {
            kylver_rune_surface_v1::Request::AttachRing { memfd, byte_size } => {
                target.attach_ring(state, memfd, byte_size);
            }
            kylver_rune_surface_v1::Request::CommitFrame {
                slot_idx,
                frame_seq,
                instance_count,
                atlas_dirty_y_start,
                atlas_dirty_y_end,
                atlas_width,
                atlas_height,
                logical_width,
                logical_height,
                glass_blur_px,
                glass_opacity_u8,
                wants_next_frame,
            } => {
                if !valid_dimensions(logical_width, logical_height) {
                    warn!(
                        panel = %data.panel_id,
                        frame_seq,
                        logical_width,
                        logical_height,
                        max_dimension = MAX_RUNE_SURFACE_DIMENSION,
                        "rejected kylver_rune_surface_v1.commit_frame with invalid logical dimensions"
                    );
                    return;
                }

                let meta = FrameCommitMeta {
                    slot_idx,
                    frame_seq,
                    instance_count,
                    atlas_dirty_y_start,
                    atlas_dirty_y_end,
                    atlas_width,
                    atlas_height,
                    glass: PanelGlassSpec {
                        blur_px: glass_blur_px,
                        opacity_u8: u8::try_from(glass_opacity_u8).unwrap_or(u8::MAX),
                    },
                    wants_next_frame: wants_next_frame != 0,
                };

                target.commit_frame(state, meta, (logical_width, logical_height));
            }
            kylver_rune_surface_v1::Request::SetRenderScale { scale_120 } => {
                if let Some(record) = state.rune_surfaces.by_panel_id_mut(data.panel_id) {
                    record.render_scale_120 = Some(scale_120.clamp(60, 1200));
                }
            }
            kylver_rune_surface_v1::Request::Destroy
                if state
                    .rune_surfaces
                    .remove_surface(&data.surface_id, data.panel_id)
                    .is_some() =>
            {
                state.needs_redraw = true;
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &KylverRuneSurfaceV1,
        data: &RuneSurfaceResourceData,
    ) {
        if state
            .rune_surfaces
            .remove_surface(&data.surface_id, data.panel_id)
            .is_some()
        {
            state.needs_redraw = true;
        }
    }
}

fn valid_dimensions(width: u32, height: u32) -> bool {
    width != 0
        && height != 0
        && width <= MAX_RUNE_SURFACE_DIMENSION
        && height <= MAX_RUNE_SURFACE_DIMENSION
}

fn exceeds_ring_caps(layout: &RingLayout) -> bool {
    layout.max_instances() > MAX_RUNE_RING_INSTANCES
        || layout.atlas_width() > MAX_RUNE_ATLAS_WIDTH
        || layout.atlas_max_height() > MAX_RUNE_ATLAS_HEIGHT
}

struct SurfaceTarget<'a> {
    data: &'a RuneSurfaceResourceData,
    resource: &'a KylverRuneSurfaceV1,
}

impl SurfaceTarget<'_> {
    fn attach_ring(&self, state: &mut KylverState, memfd: OwnedFd, byte_size: u32) {
        let byte_size_usize = usize::try_from(byte_size).unwrap_or(usize::MAX);
        if byte_size_usize > MAX_RUNE_RING_BYTE_SIZE {
            warn!(
                panel = %self.data.panel_id,
                byte_size,
                max_byte_size = MAX_RUNE_RING_BYTE_SIZE,
                "rejected oversized memfd ring on kylver_rune_surface_v1.attach_ring"
            );
            return;
        }
        let retained_fd = memfd.try_clone().ok();
        match ShmRingReader::from_fd(memfd, byte_size_usize) {
            Ok(reader) => {
                let layout = *reader.layout();
                if exceeds_ring_caps(&layout) {
                    warn!(
                        panel = %self.data.panel_id,
                        byte_size,
                        max_instances = layout.max_instances(),
                        atlas_width = layout.atlas_width(),
                        atlas_max_height = layout.atlas_max_height(),
                        "rejected memfd ring exceeding unprivileged layout caps on kylver_rune_surface_v1.attach_ring"
                    );
                    return;
                }
                if let Some(record) = state.rune_surfaces.by_panel_id_mut(self.data.panel_id) {
                    record.ring_layout = Some(layout);
                    record.ring_fd = retained_fd.map(|fd| (fd, byte_size_usize));
                    record.pending_ring = Some(reader);
                    record.ack_superseded(self.resource);
                    state.needs_redraw = true;
                    debug!(
                        panel = %self.data.panel_id,
                        byte_size,
                        max_instances = layout.max_instances(),
                        atlas_width = layout.atlas_width(),
                        atlas_max_height = layout.atlas_max_height(),
                        "attached validated memfd ring to kylver_rune_surface_v1"
                    );
                }
            }
            Err(err) => {
                warn!(
                    panel = %self.data.panel_id,
                    byte_size,
                    error = %err,
                    "rejected invalid memfd ring on kylver_rune_surface_v1.attach_ring"
                );
            }
        }
    }

    fn commit_frame(
        &self,
        state: &mut KylverState,
        meta: FrameCommitMeta,
        (logical_width, logical_height): (u32, u32),
    ) {
        let headless_ack = !state.track_renderer_buffers;
        let Some(record) = state.rune_surfaces.by_panel_id_mut(self.data.panel_id) else {
            return;
        };
        if !record.accepts_frame(self.data.panel_id, &meta) {
            return;
        }
        record.logical_width = logical_width;
        record.logical_height = logical_height;
        record.last_glass = meta.glass;
        record.wants_next_frame = meta.wants_next_frame;
        let surface = record.surface.clone();
        let logical_size = record.logical_size();
        if headless_ack {
            record.ack_headless(self.resource, meta);
        } else {
            // Only emit `frame_done` immediately for commits not retained in
            // `superseded_atlas_commits`; retained commits hold their ring slot until
            // `MemfdPanelHost` reads their dirty glyph atlas rows (or they are
            // explicitly evicted).
            let evicted = coalesce_pending_commit(
                &mut record.pending_commit,
                &mut record.superseded_atlas_commits,
                meta,
                record.ring_layout.is_some(),
            );
            if self.resource.is_alive() {
                for old in evicted {
                    self.resource.frame_done(old.slot_idx, old.frame_seq);
                }
            }
            state.needs_redraw = true;
        }
        self.sync_window(state, &surface, logical_size);
    }

    fn sync_window(
        &self,
        state: &mut KylverState,
        surface: &WlSurface,
        logical_size: Option<Size>,
    ) {
        let Some(&win_id) = state.surface_to_window.get(&self.data.surface_id) else {
            return;
        };
        let committed_size =
            resolve_committed_surface_size(surface, state.track_renderer_buffers, logical_size)
                .or(logical_size);
        state.apply_committed_window_size(win_id, committed_size, logical_size.is_some());
        mark_capture_damage(state, win_id);
    }
}

fn mark_capture_damage(state: &mut KylverState, win_id: kylver_core::WindowId) {
    if !state.core.is_locked() && state.image_capture.has_damage_tracking_sessions() {
        state.image_capture.mark_window_dirty(win_id);
        if state.is_window_visible(win_id) {
            if let Some(out_name) = state
                .core
                .output_for_window(win_id)
                .and_then(|oid| state.outputs.get(oid))
                .map(|out| out.info.name.clone())
            {
                state.image_capture.mark_output_dirty(&out_name);
            } else {
                state.image_capture.mark_all_outputs_dirty();
            }
        }
    }
}

impl RuneSurfaceRecord {
    fn accepts_frame(&self, panel_id: PanelId, meta: &FrameCommitMeta) -> bool {
        let frame_seq = meta.frame_seq;
        if !self.surface.is_alive() {
            debug!(
                panel = %panel_id,
                frame_seq,
                "ignored kylver_rune_surface_v1.commit_frame for dead wl_surface"
            );
            return false;
        }
        let Some(ref layout) = self.ring_layout else {
            warn!(
                panel = %panel_id,
                frame_seq,
                "rejected kylver_rune_surface_v1.commit_frame without an attached memfd ring"
            );
            return false;
        };
        if let Err(err) = layout.validate_commit(meta) {
            warn!(
                panel = %panel_id,
                frame_seq,
                error = %err,
                "rejected out-of-bounds kylver_rune_surface_v1.commit_frame metadata"
            );
            return false;
        }
        true
    }

    fn ack_superseded(&mut self, resource: &KylverRuneSurfaceV1) {
        for old in self.superseded_atlas_commits.drain(..) {
            if resource.is_alive() {
                resource.frame_done(old.slot_idx, old.frame_seq);
            }
        }
    }

    fn ack_headless(&mut self, resource: &KylverRuneSurfaceV1, meta: FrameCommitMeta) {
        self.ack_superseded(resource);
        if let Some(prev) = self.pending_commit.take()
            && resource.is_alive()
        {
            resource.frame_done(prev.slot_idx, prev.frame_seq);
        }
        self.last_frame_seq = Some(meta.frame_seq);
        if resource.is_alive() {
            resource.frame_done(meta.slot_idx, meta.frame_seq);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_rune_ring_byte_size_matches_max_valid_v2_ring_layout() {
        let max_layout = RingLayout::with_image_region(
            MAX_RUNE_RING_INSTANCES,
            MAX_RUNE_ATLAS_WIDTH,
            MAX_RUNE_ATLAS_HEIGHT,
            MAX_IMAGE_REGION_BYTES,
        )
        .expect("max v2 ring layout must be valid");
        assert_eq!(MAX_RUNE_RING_BYTE_SIZE, max_layout.total_byte_size());
        assert!(
            u32::try_from(MAX_RUNE_RING_BYTE_SIZE).is_ok(),
            "MAX_RUNE_RING_BYTE_SIZE must fit in Wayland u32 byte_size"
        );

        // A valid 73 MiB double-buffered v2 ring (e.g. 32 MiB per-slot image region) must fit
        // well within MAX_RUNE_RING_BYTE_SIZE.
        let v2_73mib = RingLayout::with_image_region(4096, 2048, 2048, 32 * 1024 * 1024)
            .expect("73 MiB v2 ring layout");
        assert!(v2_73mib.total_byte_size() > 64 * 1024 * 1024);
        assert!(v2_73mib.total_byte_size() <= MAX_RUNE_RING_BYTE_SIZE);
    }
}
