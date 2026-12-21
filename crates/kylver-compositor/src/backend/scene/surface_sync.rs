// SPDX-License-Identifier: MIT

//! Wayland client surface buffer synchronization (DMA-BUF, `wl_shm`, and single-pixel buffers).

use std::collections::HashSet;

use kylver_core::{Rect, WindowId};
use kylver_gpu::{
    ClientBufferId, ClientDmabufDesc, DmabufPlaneDesc, GpuError, MAX_DMABUF_PLANES,
    SceneTextureKey, SinglePixelTextureCache, VulkanHostContext,
};
use smithay::{
    backend::allocator::{Buffer as AllocatorBuffer, dmabuf::Dmabuf},
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{
        Resource,
        backend::ObjectId,
        protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
    },
    utils::IsAlive,
    wayland::{
        compositor::{TraversalAction, with_surface_tree_downward},
        dmabuf::get_dmabuf,
        single_pixel_buffer::get_single_pixel_buffer,
    },
};
use tracing::{debug, trace};

use crate::{
    state::{KylverState, surface_content_commit_seq},
    xwayland::ManagedWindow,
};

use super::{
    StageBSceneHost,
    damage::collect_surface_damage_since,
    surface_extract::{
        ExtractedSurfaceBuffer, SurfaceBufferExtract, extract_surface_buffer_state,
        with_wl_shm_buffer_bytes,
    },
    types::{ResolvedSurfaceBuffer, SyncedSurfaceBuffers},
};

struct SurfaceSyncBatch {
    synced: SyncedSurfaceBuffers,
    active_dmabuf_set: HashSet<ClientBufferId>,
    visited_surfaces: HashSet<ObjectId>,
    surfaces_scratch: Vec<WlSurface>,
}

struct ShmUploadSpec<'a> {
    buffer_id: ClientBufferId,
    damage_rects: &'a [(u32, u32, u32, u32)],
    use_damage: bool,
}

fn push_managed_window_roots(managed: &ManagedWindow, root_surfaces: &mut Vec<WlSurface>) {
    if let Some(surface) = managed.wl_surface() {
        root_surfaces.push(surface);
    }
    if let ManagedWindow::Wayland(toplevel) = managed {
        for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
            root_surfaces.push(popup.wl_surface().clone());
        }
    }
}

fn collect_auxiliary_root_surfaces(state: &KylverState, root_surfaces: &mut Vec<WlSurface>) {
    for or_win in &state.override_redirect_windows {
        if or_win.alive()
            && let Some(surface) = or_win.wl_surface()
        {
            root_surfaces.push(surface);
        }
    }
    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
    {
        root_surfaces.push(dnd_icon.surface.clone());
    }
    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
    {
        root_surfaces.push(cursor_surface.clone());
    }
}

fn collect_live_root_surfaces(
    state: &KylverState,
    extra_window: Option<WindowId>,
    root_surfaces: &mut Vec<WlSurface>,
) {
    // Sync ALL live managed windows (including off-workspace and stashed windows) so last-
    // committed DMA-BUF / SHM GPU textures are never evicted merely because a window moved
    // off-workspace or entered Stash, and remain ready on frame 0 when global `Mod+O` opens.
    for managed in state.windows.values() {
        push_managed_window_roots(managed, root_surfaces);
    }
    if let Some(managed) = extra_window.and_then(|id| state.windows.get(&id)) {
        push_managed_window_roots(managed, root_surfaces);
    }
    collect_auxiliary_root_surfaces(state, root_surfaces);
}

fn expand_surface_tree(
    root: &WlSurface,
    visited: &mut HashSet<ObjectId>,
    out: &mut Vec<WlSurface>,
) {
    with_surface_tree_downward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |surf, _, ()| {
            if visited.insert(surf.id()) {
                out.push(surf.clone());
            }
        },
        |_, _, ()| true,
    );
}

fn scale_cached_fallback_for_xwayland(
    mut cached: ResolvedSurfaceBuffer,
    xw_scale: Option<(f64, f64)>,
) -> ResolvedSurfaceBuffer {
    if let Some((sx, sy)) = xw_scale
        && !matches!(cached.texture_key, SceneTextureKey::SinglePixel(_))
    {
        let (bw, bh) = if cached.buffer_transform.swaps_axes() {
            (cached.buffer_size.1, cached.buffer_size.0)
        } else {
            (cached.buffer_size.0, cached.buffer_size.1)
        };
        cached.surface_size = (
            (f64::from(bw.max(1)) / sx).round().max(1.0) as i32,
            (f64::from(bh.max(1)) / sy).round().max(1.0) as i32,
        );
    }
    cached
}

fn apply_xwayland_surface_scale(
    extracted: &mut ExtractedSurfaceBuffer,
    xw_scale: Option<(f64, f64)>,
) {
    if let Some((sx, sy)) = xw_scale {
        extracted.surface_size = (
            (f64::from(extracted.surface_size.0.max(1)) / sx)
                .round()
                .max(1.0) as i32,
            (f64::from(extracted.surface_size.1.max(1)) / sy)
                .round()
                .max(1.0) as i32,
        );
    }
}

impl StageBSceneHost {
    /// Synchronizes committed Wayland client buffers (DMA-BUF, `wl_shm`, and
    /// `wp_single_pixel_buffer_v1`) across all live managed windows, subsurfaces, `xdg_popup`s,
    /// XWayland override-redirect windows, drag-and-drop icons, and client cursor surfaces.
    ///
    /// Uses [`KylverState`]'s unified [`ClientBufferId`] namespace so destroyed `wl_buffer` IDs
    /// drained from [`KylverState::take_evicted_client_buffers`] can be passed directly into
    /// [`Self::evict_client_buffers`].
    ///
    /// Returns a [`SyncedSurfaceBuffers`] map of resolved [`SceneTextureKey`]s plus the
    /// deduplicated list of active DMA-BUF [`ClientBufferId`]s requiring Vulkan foreign-queue
    /// acquire/release barriers around the scene pass.
    pub fn sync_surface_buffers(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
    ) -> SyncedSurfaceBuffers {
        self.sync_surface_buffers_with_extra(ctx, state, None)
    }

    pub(super) fn sync_surface_buffers_with_extra(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        extra_window: Option<WindowId>,
    ) -> SyncedSurfaceBuffers {
        let mut batch = SurfaceSyncBatch {
            synced: SyncedSurfaceBuffers::default(),
            active_dmabuf_set: std::mem::take(&mut self.active_dmabuf_set_scratch),
            visited_surfaces: std::mem::take(&mut self.visited_surfaces_scratch),
            surfaces_scratch: std::mem::take(&mut self.all_surfaces_scratch),
        };
        let mut root_surfaces = std::mem::take(&mut self.root_surfaces_scratch);
        let mut pruned_retired_ids = std::mem::take(&mut self.pruned_retired_scratch);

        batch.active_dmabuf_set.clear();
        batch.visited_surfaces.clear();
        batch.surfaces_scratch.clear();
        root_surfaces.clear();
        pruned_retired_ids.clear();

        collect_live_root_surfaces(state, extra_window, &mut root_surfaces);
        for root in root_surfaces.drain(..) {
            expand_surface_tree(
                &root,
                &mut batch.visited_surfaces,
                &mut batch.surfaces_scratch,
            );
        }

        self.sync_batch_surfaces(ctx, state, &mut batch);
        self.sync_ime_popup_surfaces(ctx, state, &mut batch);
        self.prune_dead_surface_tracking(&batch.visited_surfaces, &mut pruned_retired_ids);

        batch.visited_surfaces.clear();
        batch.active_dmabuf_set.clear();
        self.active_dmabuf_set_scratch = batch.active_dmabuf_set;
        self.visited_surfaces_scratch = batch.visited_surfaces;
        self.root_surfaces_scratch = root_surfaces;
        self.all_surfaces_scratch = batch.surfaces_scratch;
        self.pruned_retired_scratch = pruned_retired_ids;

        batch.synced
    }

    fn sync_batch_surfaces(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        batch: &mut SurfaceSyncBatch,
    ) {
        for surface in &batch.surfaces_scratch {
            let Some(resolved) = self.sync_single_surface(ctx, state, surface) else {
                continue;
            };
            let dmabuf_id = resolved.is_dmabuf.then_some(resolved.buffer_id).flatten();
            if let Some(buf_id) = dmabuf_id
                && batch.active_dmabuf_set.insert(buf_id)
            {
                batch.synced.active_dmabuf_ids.push(buf_id);
            }
            batch.synced.surfaces.insert(surface.id(), resolved);
        }
        batch.surfaces_scratch.clear();
    }

    fn prune_dead_surface_tracking(
        &mut self,
        visited_surfaces: &HashSet<ObjectId>,
        pruned_retired_ids: &mut Vec<ClientBufferId>,
    ) {
        // Prune retired commit-then-destroy buffers, SHM commits, and fallback tracking for
        // surfaces that are no longer live, evicting their GPU textures cleanly.
        self.retired_surface_buffers.retain(|surf_id, (_, cid)| {
            if visited_surfaces.contains(surf_id) {
                true
            } else {
                pruned_retired_ids.push(*cid);
                false
            }
        });
        if !pruned_retired_ids.is_empty() {
            self.evict_client_buffers(pruned_retired_ids);
            pruned_retired_ids.clear();
        }
        self.shm_commits
            .retain(|(surf_id, _), _| visited_surfaces.contains(surf_id));
        self.surface_commit_revs
            .retain(|surf_id, _| visited_surfaces.contains(surf_id));
        self.fallback_surfaces
            .retain(|surf_id, _| visited_surfaces.contains(surf_id));
    }

    /// Uploads active `zwp_input_method_v2` candidate popup surfaces (and their subsurface trees)
    /// into [`Self::shm_cache`], [`Self::dmabuf_cache`], or [`Self::single_pixel_cache`].
    ///
    /// Strictly skipped while `state.core.is_locked()` is `true` so pre-lock IME candidate buffers
    /// are never uploaded or exposed on locked frames.
    fn sync_ime_popup_surfaces(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        batch: &mut SurfaceSyncBatch,
    ) {
        if state.core.is_locked() {
            return;
        }
        batch.surfaces_scratch.clear();
        for popup in state.ime.visible_popups() {
            expand_surface_tree(
                popup.surface.wl_surface(),
                &mut batch.visited_surfaces,
                &mut batch.surfaces_scratch,
            );
        }
        self.sync_batch_surfaces(ctx, state, batch);
    }

    pub(super) fn sync_surface_roots<'a>(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        roots: impl IntoIterator<Item = &'a WlSurface>,
    ) -> SyncedSurfaceBuffers {
        let mut batch = SurfaceSyncBatch {
            synced: SyncedSurfaceBuffers::default(),
            active_dmabuf_set: HashSet::new(),
            visited_surfaces: HashSet::new(),
            surfaces_scratch: Vec::new(),
        };
        for root in roots {
            expand_surface_tree(
                root,
                &mut batch.visited_surfaces,
                &mut batch.surfaces_scratch,
            );
        }
        self.sync_batch_surfaces(ctx, state, &mut batch);
        batch.synced
    }

    /// Synchronizes GPU buffers **only** for the committed lock surface (if standard Wayland
    /// `wl_shm`/DMA-BUF/single-pixel) and optional lock-client cursor surface.
    pub(super) fn sync_lock_surface_buffers(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        surfaces: (Option<&WlSurface>, Option<&WlSurface>),
    ) -> SyncedSurfaceBuffers {
        self.sync_surface_roots(ctx, state, surfaces.0.into_iter().chain(surfaces.1))
    }

    fn clear_retired_surface(&mut self, surface_id: &ObjectId) {
        if let Some((_, prev_retired)) = self.retired_surface_buffers.remove(surface_id) {
            self.evict_client_buffers(&[prev_retired]);
        }
    }

    fn resolve_surface_buffer_id(
        &mut self,
        state: &mut KylverState,
        surface_id: &ObjectId,
        wl_buffer: &WlBuffer,
    ) -> ClientBufferId {
        if wl_buffer.is_alive() {
            let live_id = state.client_buffer_id(wl_buffer);
            if let Some((_, prev_retired)) = self.retired_surface_buffers.remove(surface_id)
                && prev_retired != live_id
            {
                self.evict_client_buffers(&[prev_retired]);
            }
            return live_id;
        }
        let wl_buf_obj = wl_buffer.id();
        if let Some((cached_obj, cached_id)) = self.retired_surface_buffers.get(surface_id)
            && *cached_obj == wl_buf_obj
        {
            return *cached_id;
        }
        let retired_id = state.client_buffer_id(wl_buffer);
        if let Some((_, prev_retired)) = self
            .retired_surface_buffers
            .insert(surface_id.clone(), (wl_buf_obj, retired_id))
            && prev_retired != retired_id
        {
            self.evict_client_buffers(&[prev_retired]);
        }
        retired_id
    }

    fn advance_surface_commit_rev(
        &mut self,
        surface: &WlSurface,
        extracted: &ExtractedSurfaceBuffer,
        buffer_id: ClientBufferId,
    ) -> bool {
        let surface_id = surface.id();
        let is_fallback = extracted.commit.is_none();
        let surface_seq = surface_content_commit_seq(surface);
        let commit_changed = is_fallback
            || self.surface_commit_revs.get(&surface_id).is_none_or(
                |&(prev_commit, prev_buf, prev_seq, _)| {
                    prev_commit != extracted.commit
                        || prev_buf != Some(buffer_id)
                        || prev_seq != surface_seq
                },
            );
        if commit_changed {
            let rev = self.next_surface_content_rev;
            self.next_surface_content_rev = self.next_surface_content_rev.wrapping_add(1).max(1);
            self.surface_commit_revs.insert(
                surface_id,
                (extracted.commit, Some(buffer_id), surface_seq, rev),
            );
            self.buffer_commit_revs.insert(buffer_id, rev);
        }
        commit_changed
    }

    fn sync_single_pixel_surface(
        &mut self,
        ctx: &VulkanHostContext,
        surface: &WlSurface,
        extracted: &ExtractedSurfaceBuffer,
    ) -> Option<ResolvedSurfaceBuffer> {
        let surface_id = surface.id();
        let spb = get_single_pixel_buffer(&extracted.wl_buffer).ok()?;
        self.clear_retired_surface(&surface_id);
        let rgba = SinglePixelTextureCache::rgba8_from_wp_u32(spb.r, spb.g, spb.b, spb.a);
        let is_fallback = extracted.commit.is_none();
        if is_fallback {
            extracted.wl_buffer.release();
        }
        if !super::hdr_helpers::surface_desc_is_hdr(surface) {
            match self
                .single_pixel_cache
                .get_or_create_with_evicted(ctx, rgba)
            {
                Ok((_, Some(evicted_rgba))) => {
                    let _ = self
                        .compositor
                        .evict_texture(SceneTextureKey::SinglePixel(evicted_rgba));
                }
                Ok((_, None)) => {}
                Err(err) => {
                    debug!(error = %err, "single-pixel texture cache creation failed");
                    return None;
                }
            }
        }
        let resolved = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::SinglePixel(rgba),
            buffer_id: None,
            buffer_size: (1, 1),
            surface_size: extracted.surface_size,
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: extracted.commit,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: extracted.buffer_transform,
            is_opaque: spb.a == u32::MAX,
            single_pixel_u32: Some([spb.r, spb.g, spb.b, spb.a]),
            held_buffer: None,
        };
        if is_fallback {
            self.fallback_surfaces.insert(surface_id, resolved.clone());
        }
        Some(resolved)
    }

    fn sync_dmabuf_surface(
        &mut self,
        ctx: &VulkanHostContext,
        buffer_id: ClientBufferId,
        extracted_and_dmabuf: (ExtractedSurfaceBuffer, &Dmabuf),
    ) -> Option<ResolvedSurfaceBuffer> {
        let (extracted, dmabuf) = extracted_and_dmabuf;
        let width = u32::try_from(dmabuf.size().w).ok()?;
        let height = u32::try_from(dmabuf.size().h).ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        let fmt = dmabuf.format();
        let fourcc = fmt.code as u32;
        let modifier = u64::from(fmt.modifier);

        let imported =
            self.import_dmabuf_texture(ctx, buffer_id, (dmabuf, width, height, fourcc, modifier));
        match imported {
            Ok(imported) => Some(ResolvedSurfaceBuffer {
                texture_key: SceneTextureKey::ClientBuffer(buffer_id),
                buffer_id: Some(buffer_id),
                buffer_size: (width, height),
                surface_size: extracted.surface_size,
                src_uv: extracted.src_uv,
                commit: extracted.commit,
                is_dmabuf: true,
                dmabuf_format: Some((fourcc, modifier)),
                buffer_transform: extracted.buffer_transform,
                is_opaque: extracted.is_opaque || imported.format().is_opaque,
                single_pixel_u32: None,
                held_buffer: extracted.held_buffer,
            }),
            Err(err) => {
                debug!(
                    buffer = %buffer_id,
                    error = %err,
                    "DMA-BUF import failed for client surface"
                );
                None
            }
        }
    }

    fn import_dmabuf_texture(
        &mut self,
        ctx: &VulkanHostContext,
        buffer_id: ClientBufferId,
        meta: (&Dmabuf, u32, u32, u32, u64),
    ) -> Result<&kylver_gpu::ImportedClientTexture, GpuError> {
        if self.dmabuf_cache.contains(buffer_id) {
            return Ok(self.dmabuf_cache.get(buffer_id).expect("checked contains"));
        }
        let (dmabuf, width, height, fourcc, modifier) = meta;
        let mut planes = Vec::with_capacity(dmabuf.num_planes().min(MAX_DMABUF_PLANES));
        for ((fd, offset), stride) in dmabuf
            .handles()
            .zip(dmabuf.offsets())
            .zip(dmabuf.strides())
            .take(MAX_DMABUF_PLANES)
        {
            planes.push(DmabufPlaneDesc { fd, offset, stride });
        }
        let desc = ClientDmabufDesc {
            width,
            height,
            fourcc,
            modifier,
            planes: &planes,
        };
        self.dmabuf_cache.get_or_import(ctx, buffer_id, &desc)
    }

    fn try_reuse_cached_shm(
        &self,
        extracted: &ExtractedSurfaceBuffer,
        shm_key: &(ObjectId, ClientBufferId),
        commit_changed: bool,
    ) -> Option<ResolvedSurfaceBuffer> {
        let prev_shm_commit = self.shm_commits.get(shm_key).copied();
        let commit_matches = extracted.commit.is_some() && prev_shm_commit == extracted.commit;
        if commit_changed || !commit_matches {
            return None;
        }
        let buffer_id = shm_key.1;
        let cached = self.shm_cache.get(buffer_id)?;
        Some(ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(buffer_id),
            buffer_id: Some(buffer_id),
            buffer_size: (cached.width(), cached.height()),
            surface_size: extracted.surface_size,
            src_uv: extracted.src_uv,
            commit: extracted.commit,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: extracted.buffer_transform,
            is_opaque: extracted.is_opaque || cached.format().is_opaque,
            single_pixel_u32: None,
            held_buffer: None,
        })
    }

    fn upload_shm_buffer_pixels(
        &mut self,
        ctx: &VulkanHostContext,
        wl_buffer: &WlBuffer,
        upload_spec: ShmUploadSpec<'_>,
    ) -> Result<Result<(u32, u32, bool), GpuError>, String> {
        let ShmUploadSpec {
            buffer_id,
            damage_rects,
            use_damage,
        } = upload_spec;
        with_wl_shm_buffer_bytes(wl_buffer, |validated, pixels| {
            let imported = if use_damage {
                self.shm_cache.upload_damage(
                    ctx,
                    buffer_id,
                    validated.width,
                    validated.height,
                    validated.stride,
                    validated.format,
                    pixels,
                    damage_rects,
                )
            } else {
                self.shm_cache.upload_full(
                    ctx,
                    buffer_id,
                    validated.width,
                    validated.height,
                    validated.stride,
                    validated.format,
                    pixels,
                )
            }?;
            Ok::<_, GpuError>((
                validated.width,
                validated.height,
                imported.format().is_opaque,
            ))
        })
    }

    fn sync_shm_surface(
        &mut self,
        ctx: &VulkanHostContext,
        surface: &WlSurface,
        state_in: (ExtractedSurfaceBuffer, ClientBufferId, bool),
    ) -> Option<ResolvedSurfaceBuffer> {
        let (extracted, buffer_id, commit_changed) = state_in;
        let surface_id = surface.id();
        let shm_key = (surface_id.clone(), buffer_id);
        if let Some(cached) = self.try_reuse_cached_shm(&extracted, &shm_key, commit_changed) {
            return Some(cached);
        }

        let prev_shm_commit = self.shm_commits.get(&shm_key).copied();
        let damage_rects = prev_shm_commit
            .map(|prev| collect_surface_damage_since(surface, Some(prev)))
            .unwrap_or_default();
        let use_damage = prev_shm_commit.is_some()
            && !damage_rects.is_empty()
            && self.shm_cache.contains(buffer_id);

        let upload_res = self.upload_shm_buffer_pixels(
            ctx,
            &extracted.wl_buffer,
            ShmUploadSpec {
                buffer_id,
                damage_rects: &damage_rects,
                use_damage,
            },
        );

        let is_fallback = extracted.commit.is_none();
        if is_fallback {
            extracted.wl_buffer.release();
        }

        self.finalize_shm_upload(upload_res, shm_key, extracted)
    }

    fn finalize_shm_upload(
        &mut self,
        upload_res: Result<Result<(u32, u32, bool), GpuError>, String>,
        shm_key: (ObjectId, ClientBufferId),
        extracted: ExtractedSurfaceBuffer,
    ) -> Option<ResolvedSurfaceBuffer> {
        let (surface_id, buffer_id) = shm_key.clone();
        match upload_res {
            Ok(Ok((width, height, format_is_opaque))) => {
                if let Some(commit) = extracted.commit {
                    self.shm_commits.insert(shm_key, commit);
                }
                let resolved = ResolvedSurfaceBuffer {
                    texture_key: SceneTextureKey::ShmBuffer(buffer_id),
                    buffer_id: Some(buffer_id),
                    buffer_size: (width, height),
                    surface_size: extracted.surface_size,
                    src_uv: extracted.src_uv,
                    commit: extracted.commit,
                    is_dmabuf: false,
                    dmabuf_format: None,
                    buffer_transform: extracted.buffer_transform,
                    is_opaque: extracted.is_opaque || format_is_opaque,
                    single_pixel_u32: None,
                    held_buffer: None,
                };
                if extracted.commit.is_none() {
                    self.fallback_surfaces.insert(surface_id, resolved.clone());
                }
                Some(resolved)
            }
            Ok(Err(err)) => {
                trace!(buffer = %buffer_id, error = %err, "wl_shm upload failed");
                None
            }
            Err(err) => {
                self.shm_cache.evict(buffer_id);
                self.shm_commits.remove(&shm_key);
                trace!(buffer = %buffer_id, error = %err, "skipping unsupported wl_buffer");
                None
            }
        }
    }

    pub(super) fn sync_single_surface(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        surface: &WlSurface,
    ) -> Option<ResolvedSurfaceBuffer> {
        let surface_id = surface.id();
        let xw_scale = state.xwayland_surface_scale(surface);
        let mut extracted = match extract_surface_buffer_state(surface) {
            SurfaceBufferExtract::Renderer(buf) => {
                self.fallback_surfaces.remove(&surface_id);
                buf
            }
            SurfaceBufferExtract::FallbackNew(buf) => buf,
            SurfaceBufferExtract::FallbackRemoved => {
                self.fallback_surfaces.remove(&surface_id);
                self.surface_commit_revs.remove(&surface_id);
                self.clear_retired_surface(&surface_id);
                return None;
            }
            SurfaceBufferExtract::FallbackUnchanged => {
                return self
                    .fallback_surfaces
                    .get(&surface_id)
                    .cloned()
                    .map(|cached| scale_cached_fallback_for_xwayland(cached, xw_scale));
            }
            SurfaceBufferExtract::None => {
                self.surface_commit_revs.remove(&surface_id);
                self.clear_retired_surface(&surface_id);
                return None;
            }
        };

        apply_xwayland_surface_scale(&mut extracted, xw_scale);
        let is_fallback = extracted.commit.is_none();

        if get_single_pixel_buffer(&extracted.wl_buffer).is_ok() {
            return self.sync_single_pixel_surface(ctx, surface, &extracted);
        }

        let buffer_id = self.resolve_surface_buffer_id(state, &surface_id, &extracted.wl_buffer);
        let commit_changed = self.advance_surface_commit_rev(surface, &extracted, buffer_id);

        if let Ok(dmabuf) = get_dmabuf(&extracted.wl_buffer).cloned() {
            let resolved = self.sync_dmabuf_surface(ctx, buffer_id, (extracted, &dmabuf))?;
            if is_fallback {
                self.fallback_surfaces.insert(surface_id, resolved.clone());
            }
            return Some(resolved);
        }

        self.sync_shm_surface(ctx, surface, (extracted, buffer_id, commit_changed))
    }
}
