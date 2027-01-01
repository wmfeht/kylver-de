// SPDX-License-Identifier: MIT

use std::time::Instant;

use smithay::{
    backend::{
        allocator::{Buffer as _, dmabuf::Dmabuf},
        renderer::sync::Fence,
    },
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, Resource,
        protocol::{
            wl_buffer,
            wl_region::{self, WlRegion},
            wl_surface::WlSurface,
        },
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            RectangleKind, RegionAttributes, RegionUserData, SubsurfaceCachedState,
            SurfaceAttributes, SurfaceData, add_blocker, add_pre_commit_hook, get_parent,
            with_states,
        },
        content_type::ContentTypeSurfaceCachedState,
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState},
        presentation::PresentationFeedbackCachedState,
        shm::{ShmHandler, ShmState},
        viewporter::ViewportCachedState,
    },
    xwayland::XWaylandClientData,
};
use tracing::{debug, warn};

use super::{ClientState, KylverState, PendingBufferCommitKind, PendingCommitInfo};

type RegionRects = Vec<(
    RectangleKind,
    smithay::utils::Rectangle<i32, smithay::utils::Logical>,
)>;

fn regions_differ(pending: &Option<RegionAttributes>, current: &Option<RegionRects>) -> bool {
    match (pending, current) {
        (None, None) => false,
        (Some(p), Some(c)) => {
            p.rects.len() != c.len()
                || p.rects.iter().zip(c.iter()).any(|((pk, pr), (ck, cr))| {
                    std::mem::discriminant(pk) != std::mem::discriminant(ck) || pr != cr
                })
        }
        _ => true,
    }
}

fn classify_surface_attr_commit(states: &SurfaceData) -> (PendingBufferCommitKind, bool, bool) {
    let mut cached = states.cached_state.get::<SurfaceAttributes>();
    let cur_scale = cached.current().buffer_scale;
    let cur_transform = cached.current().buffer_transform;
    let cur_opaque_rects = cached
        .current()
        .opaque_region
        .as_ref()
        .map(|r| r.rects.clone());
    let cur_input_rects = cached
        .current()
        .input_region
        .as_ref()
        .map(|r| r.rects.clone());
    let pending = cached.pending();
    let kind = match pending.buffer.as_ref() {
        Some(BufferAssignment::NewBuffer(_)) => PendingBufferCommitKind::NewBuffer,
        Some(BufferAssignment::Removed) => PendingBufferCommitKind::Removed,
        None => PendingBufferCommitKind::None,
    };
    let opaque_changed = regions_differ(&pending.opaque_region, &cur_opaque_rects);
    let input_region_changed = regions_differ(&pending.input_region, &cur_input_rects);
    let dirty = kind != PendingBufferCommitKind::None
        || !pending.damage.is_empty()
        || pending.buffer_delta.is_some()
        || pending.buffer_scale != cur_scale
        || pending.buffer_transform != cur_transform
        || opaque_changed;
    (kind, dirty, input_region_changed)
}

fn has_non_attr_visual_dirty(states: &SurfaceData, is_subsurface: bool) -> bool {
    {
        let mut vp = states.cached_state.get::<ViewportCachedState>();
        let cur_src = vp.current().src;
        let cur_size = vp.current().size();
        let pending = vp.pending();
        if pending.src != cur_src || pending.size() != cur_size {
            return true;
        }
    }
    if is_subsurface {
        let mut sub = states.cached_state.get::<SubsurfaceCachedState>();
        let cur_loc = sub.current().location;
        if sub.pending().location != cur_loc {
            return true;
        }
    }
    {
        let mut pres = states.cached_state.get::<PresentationFeedbackCachedState>();
        if !pres.pending().callbacks.is_empty() {
            return true;
        }
    }
    {
        let mut ct = states.cached_state.get::<ContentTypeSurfaceCachedState>();
        let cur_ct = *ct.current().content_type();
        if *ct.pending().content_type() != cur_ct {
            return true;
        }
    }
    crate::frame_pacing::has_pending_fifo_set_barrier(states)
        || crate::alpha_modifier::has_pending_alpha_modifier_dirty(states)
        || crate::background_effect::has_pending_blur_region_dirty(states)
        || crate::color_management::has_pending_color_state_dirty(states)
}

fn record_pending_commit_info(states: &SurfaceData, info: PendingCommitInfo) {
    *states.cached_state.get::<PendingCommitInfo>().pending() = info;
}

fn attach_syncobj_acquire_blocker(
    state: &mut KylverState,
    surface: &WlSurface,
    acquire_point: smithay::wayland::drm_syncobj::DrmSyncPoint,
) {
    let Some(client) = surface.client() else {
        return;
    };
    if acquire_point.is_signaled() {
        return;
    }
    match acquire_point.generate_blocker() {
        Ok((blocker, source)) => {
            add_blocker(surface, blocker);
            state.pending_syncobj_sources.push((client, source));
        }
        Err(err) => {
            warn!(error = %err, "failed to create DRM syncobj acquire blocker");
        }
    }
}

fn pre_commit_surface_hook(state: &mut KylverState, _dh: &DisplayHandle, surface: &WlSurface) {
    let syncobj_enabled = state.drm_syncobj_state.is_some();
    let is_subsurface = get_parent(surface).is_some();
    let maybe_acquire = with_states(surface, |states| {
        let (kind, attr_dirty, input_region_changed) = classify_surface_attr_commit(states);
        let visual_dirty = attr_dirty || has_non_attr_visual_dirty(states, is_subsurface);
        record_pending_commit_info(
            states,
            PendingCommitInfo {
                kind,
                visual_dirty,
                input_region_changed,
            },
        );
        crate::alpha_modifier::mark_pending_explicit_commit(states);
        crate::background_effect::mark_pending_explicit_commit(states);
        if !syncobj_enabled || kind != PendingBufferCommitKind::NewBuffer {
            return None;
        }
        let mut sync_state = states.cached_state.get::<DrmSyncobjCachedState>();
        let pending = sync_state.pending();
        pending.release_point.as_ref()?;
        pending.acquire_point.clone()
    });
    if let Some(acquire_point) = maybe_acquire {
        attach_syncobj_acquire_blocker(state, surface, acquire_point);
    }
    crate::frame_pacing::pre_commit_frame_pacing(state, surface);
}

impl CompositorHandler for KylverState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(xwayland_data) = client.get_data::<XWaylandClientData>() {
            return &xwayland_data.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("every accepted client carries ClientState or XWaylandClientData")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        let _ = add_pre_commit_hook::<Self, _>(surface, pre_commit_surface_hook);
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.color_management
            .validate_committed_representation(surface);
        self.handle_surface_commit(surface);
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.on_surface_destroyed_frame_pacing(&surface.id());
        self.color_management.on_surface_destroyed(&surface.id());
        self.on_shortcuts_inhibit_surface_gone(&surface.id());
        self.on_toplevel_drag_surface_gone(&surface.id());
        self.on_session_toplevel_destroyed(&surface.id());
        crate::toplevel_icon::clear_surface_toplevel_icon(surface);
        crate::toplevel_tag::clear_surface_toplevel_tag(surface);
        self.unmapped_wayland_toplevels.remove(&surface.id());
        if let Some(layer_id) = self
            .layer_shell
            .record_for_surface(&surface.id())
            .map(|record| record.id)
        {
            self.remove_layer_surface(layer_id);
        }
        let removed_inhibitor = self.idle_tracker.remove_surface(surface);
        if removed_inhibitor || self.idle_tracker.inhibitor_surface_count() > 0 {
            self.recompute_idle_inhibition(Instant::now());
        }
        if removed_inhibitor {
            self.reevaluate_stashed_windows();
        }
        if matches!(&self.cursor_status, CursorImageStatus::Surface(cs) if cs == surface) {
            self.set_cursor_status(CursorImageStatus::default_named());
            self.sync_image_copy_cursors();
            self.needs_redraw = true;
        }
        if self
            .dnd_icon
            .as_ref()
            .is_some_and(|icon| icon.surface == *surface)
            && let Some(icon) = self.dnd_icon.take()
        {
            self.leave_surface_tree_all_outputs(&icon.surface);
            self.needs_redraw = true;
        }
    }
}

impl BufferHandler for KylverState {
    fn buffer_destroyed(&mut self, buffer: &wl_buffer::WlBuffer) {
        self.toplevel_icon.on_buffer_destroyed(&buffer.id());
        if let Some(id) = self.buffer_ids.remove(&buffer.id()) {
            self.evicted_client_buffers.push(id);
        }
    }
}

impl DrmSyncobjHandler for KylverState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.drm_syncobj_state.as_mut()
    }
}

impl ShmHandler for KylverState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for KylverState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        let fmt = dmabuf.format();
        let allowed = crate::syncobj::dmabuf_format_allowed_for_import(
            fmt.code as u32,
            u64::from(fmt.modifier),
            &self.render_sampleable_formats,
            &self.allowed_secondary_scanout_formats,
        ) || self
            .capture_dmabuf_format_allowed_for_import(fmt.code as u32, u64::from(fmt.modifier));
        if !allowed {
            debug!(
                fourcc = format_args!("{:#010x}", fmt.code as u32),
                modifier = format_args!("{:#x}", u64::from(fmt.modifier)),
                "rejecting dmabuf import outside R sampleable, active D scanout, and capture formats"
            );
            notifier.failed();
            return;
        }
        if notifier.successful::<Self>().is_err() {
            debug!("client disconnected before dmabuf import confirmation");
        }
    }
}

impl Dispatch<WlRegion, RegionUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &WlRegion,
        request: wl_region::Request,
        data: &RegionUserData,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_region::Request::Add { width, height, .. }
            | wl_region::Request::Subtract { width, height, .. }
                if width <= 0 || height <= 0 =>
            {
                debug!(
                    width,
                    height, "ignoring non-positive wl_region rectangle request"
                );
            }
            other => {
                <CompositorState as Dispatch<WlRegion, RegionUserData, Self>>::request(
                    state, client, resource, other, data, dhandle, data_init,
                );
            }
        }
    }
}
