// SPDX-License-Identifier: MIT

use kylver_core::{OutputCoreState, OutputId, Rect};
use kylver_gpu::wgpu;
use kylver_gpu::{BackdropBlurRegion, GpuError, MemfdPanelHost, PanelId, SceneTextureKey};
use kylver_protocol::{
    shm_ring::{FrameCommitMeta, PanelGlassSpec, ShmRingReader},
    wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};
use kylver_tokens::{Rgba, SemanticTokens};
use smithay::{
    reexports::wayland_server::Resource,
    wayland::compositor::{RectangleKind, SurfaceAttributes, with_states},
};
use tracing::warn;

use crate::{
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    rune_surface::{MAX_RUNE_SURFACE_DIMENSION, RuneSurfaceRecord},
    shell_protocol::ShellPanelRecord,
    state::KylverState,
};

use super::StageBSceneHost;

pub(super) struct PanelDrawSpec {
    pub(super) panel_id: PanelId,
    pub(super) layer: PanelLayer,
    pub(super) rect: Rect,
    pub(super) blur_regions: Vec<BackdropBlurRegion>,
    pub(super) desktop_sample_rev: u64,
    pub(super) desktop_damage_rects: Vec<Rect>,
}

#[derive(Clone, Copy)]
pub(super) struct PanelOutputFilter<'a> {
    pub(super) output_id: OutputId,
    pub(super) core_output: Option<&'a OutputCoreState>,
    pub(super) multi_output: bool,
    pub(super) logical_output_size: (u32, u32),
    pub(super) isolating_window: bool,
    pub(super) has_fullscreen: bool,
    pub(super) exclude_capture_ui: bool,
}

pub(super) trait MemfdSurfaceTarget {
    fn panel_id(&self) -> PanelId;
    fn panel_key(&self) -> &str;
    fn kind_label(&self) -> &'static str;
    fn target_size(&self) -> (u32, u32);
    fn should_defer_frame_done(&self) -> bool;
    fn send_frame_done_now(&self, slot_idx: u32, frame_seq: u32);
    fn take_pending_ring(&mut self) -> Option<ShmRingReader>;
    fn take_pending_commit(&mut self) -> Option<FrameCommitMeta>;
    fn drain_superseded_commits(&mut self) -> Vec<FrameCommitMeta>;
    fn set_last_frame_seq(&mut self, seq: u32);
}

impl MemfdSurfaceTarget for ShellPanelRecord {
    fn panel_id(&self) -> PanelId {
        self.id
    }

    fn panel_key(&self) -> &str {
        &self.panel_key
    }

    fn kind_label(&self) -> &'static str {
        "shell panel"
    }

    fn target_size(&self) -> (u32, u32) {
        self.physical_size()
    }

    fn should_defer_frame_done(&self) -> bool {
        self.visible
    }

    fn send_frame_done_now(&self, slot_idx: u32, frame_seq: u32) {
        if self.resource.is_alive() {
            self.resource.frame_done(slot_idx, frame_seq);
        }
    }

    fn take_pending_ring(&mut self) -> Option<ShmRingReader> {
        self.pending_ring.take()
    }

    fn take_pending_commit(&mut self) -> Option<FrameCommitMeta> {
        self.pending_commit.take()
    }

    fn drain_superseded_commits(&mut self) -> Vec<FrameCommitMeta> {
        std::mem::take(&mut self.superseded_atlas_commits)
    }

    fn set_last_frame_seq(&mut self, seq: u32) {
        self.last_frame_seq = Some(seq);
    }
}

impl MemfdSurfaceTarget for RuneSurfaceRecord {
    fn panel_id(&self) -> PanelId {
        self.id
    }

    fn panel_key(&self) -> &str {
        &self.panel_key
    }

    fn kind_label(&self) -> &'static str {
        "kylver_rune_surface_v1"
    }

    fn target_size(&self) -> (u32, u32) {
        // The client renders physical pixels at the preferred scale we sent it, like shell
        // panels; a logical-sized target would clip and magnify it on scaled outputs.
        let (w, h) = crate::shell_protocol::physical_panel_size(
            (self.logical_width, self.logical_height),
            self.render_scale_120(),
        );
        (
            w.clamp(1, MAX_RUNE_SURFACE_DIMENSION),
            h.clamp(1, MAX_RUNE_SURFACE_DIMENSION),
        )
    }

    fn should_defer_frame_done(&self) -> bool {
        true
    }

    fn send_frame_done_now(&self, slot_idx: u32, frame_seq: u32) {
        if self.resource.is_alive() {
            self.resource.frame_done(slot_idx, frame_seq);
        }
    }

    fn take_pending_ring(&mut self) -> Option<ShmRingReader> {
        self.pending_ring.take()
    }

    fn take_pending_commit(&mut self) -> Option<FrameCommitMeta> {
        self.pending_commit.take()
    }

    fn drain_superseded_commits(&mut self) -> Vec<FrameCommitMeta> {
        std::mem::take(&mut self.superseded_atlas_commits)
    }

    fn set_last_frame_seq(&mut self, seq: u32) {
        self.last_frame_seq = Some(seq);
    }
}

fn ack_all_pending_commits<T: MemfdSurfaceTarget>(target: &mut T) {
    for old in target.drain_superseded_commits() {
        target.send_frame_done_now(old.slot_idx, old.frame_seq);
    }
    if let Some(commit) = target.take_pending_commit() {
        target.send_frame_done_now(commit.slot_idx, commit.frame_seq);
    }
}

fn register_memfd_target<T: MemfdSurfaceTarget>(
    target: &mut T,
    panel_host: &mut MemfdPanelHost,
    size: (u32, u32),
) -> Result<bool, GpuError> {
    let id = target.panel_id();
    let Err(err) = panel_host.register_panel(id, target.panel_key(), size.0, size.1) else {
        return Ok(true);
    };
    ack_all_pending_commits(target);
    if matches!(err, GpuError::DeviceLost) {
        return Err(GpuError::DeviceLost);
    }
    warn!(
        panel = %id,
        key = %target.panel_key(),
        kind = target.kind_label(),
        error = %err,
        "failed to register surface on Stage B MemfdPanelHost"
    );
    Ok(false)
}

fn resize_memfd_target<T: MemfdSurfaceTarget>(
    target: &mut T,
    panel_host: &mut MemfdPanelHost,
    size: (u32, u32),
) -> Result<(), GpuError> {
    let id = target.panel_id();
    let Err(err) = panel_host.resize(id, size.0, size.1) else {
        return Ok(());
    };
    if matches!(err, GpuError::DeviceLost) {
        ack_all_pending_commits(target);
        return Err(GpuError::DeviceLost);
    }
    warn!(
        panel = %id,
        kind = target.kind_label(),
        width = size.0,
        height = size.1,
        error = %err,
        "failed to resize surface on Stage B MemfdPanelHost"
    );
    Ok(())
}

fn ensure_registered_or_resized<T: MemfdSurfaceTarget>(
    target: &mut T,
    panel_host: &mut MemfdPanelHost,
) -> Result<bool, GpuError> {
    let size = target.target_size();
    let Some(existing) = panel_host.panel(target.panel_id()) else {
        return register_memfd_target(target, panel_host, size);
    };
    if existing.width() != size.0 || existing.height() != size.1 {
        resize_memfd_target(target, panel_host, size)?;
    }
    Ok(true)
}

fn queue_superseded_commits<T: MemfdSurfaceTarget>(
    target: &mut T,
    panel_host: &mut MemfdPanelHost,
) -> Vec<FrameCommitMeta> {
    let id = target.panel_id();
    let mut synced = Vec::new();
    for superseded in target.drain_superseded_commits() {
        if let Err(err) = panel_host.queue_commit(id, superseded) {
            warn!(
                panel = %id,
                kind = target.kind_label(),
                frame_seq = superseded.frame_seq,
                error = %err,
                "skipping faulty superseded atlas commit"
            );
            target.send_frame_done_now(superseded.slot_idx, superseded.frame_seq);
        } else {
            synced.push(superseded);
        }
    }
    synced
}

fn ack_commit_batch<T: MemfdSurfaceTarget>(
    target: &T,
    superseded: &[FrameCommitMeta],
    commit: &FrameCommitMeta,
    deferred: Option<&mut Vec<(PanelId, u32, u32)>>,
) {
    if let Some(queue) = deferred {
        let id = target.panel_id();
        for old in superseded {
            queue.push((id, old.slot_idx, old.frame_seq));
        }
        queue.push((id, commit.slot_idx, commit.frame_seq));
    } else {
        for old in superseded {
            target.send_frame_done_now(old.slot_idx, old.frame_seq);
        }
        target.send_frame_done_now(commit.slot_idx, commit.frame_seq);
    }
}

fn attach_pending_ring<T: MemfdSurfaceTarget>(target: &mut T, panel_host: &mut MemfdPanelHost) {
    let Some(ring) = target.take_pending_ring() else {
        return;
    };
    let id = target.panel_id();
    if let Err(err) = panel_host.attach_ring(id, ring) {
        warn!(
            panel = %id,
            kind = target.kind_label(),
            error = %err,
            "failed to attach memfd ring on Stage B MemfdPanelHost"
        );
    }
}

pub(super) fn sync_single_memfd_target<T: MemfdSurfaceTarget>(
    target: &mut T,
    panel_host: &mut MemfdPanelHost,
    encoder: &mut wgpu::CommandEncoder,
    deferred: &mut Vec<(PanelId, u32, u32)>,
) -> Result<usize, GpuError> {
    if !ensure_registered_or_resized(target, panel_host)? {
        return Ok(0);
    }

    let id = target.panel_id();
    attach_pending_ring(target, panel_host);

    let Some(commit) = target.take_pending_commit() else {
        return Ok(0);
    };
    let superseded = queue_superseded_commits(target, panel_host);
    match panel_host.ingest_commit_into_encoder(id, &commit, encoder) {
        Ok(encoded) => {
            target.set_last_frame_seq(commit.frame_seq);
            let out_queue = target.should_defer_frame_done().then_some(deferred);
            ack_commit_batch(target, &superseded, &commit, out_queue);
            Ok(usize::from(encoded))
        }
        Err(GpuError::DeviceLost) => {
            ack_commit_batch(target, &superseded, &commit, None);
            Err(GpuError::DeviceLost)
        }
        Err(err) => {
            warn!(
                panel = %id,
                kind = target.kind_label(),
                frame_seq = commit.frame_seq,
                error = %err,
                "skipping faulty commit on Stage B MemfdPanelHost"
            );
            ack_commit_batch(target, &superseded, &commit, None);
            Ok(0)
        }
    }
}

pub(super) fn should_skip_rune_surface(
    record: &RuneSurfaceRecord,
    panel_host: &MemfdPanelHost,
) -> bool {
    let zero_size = record.logical_width == 0 || record.logical_height == 0;
    let unregistered = panel_host.panel(record.id).is_none();
    record.pending_commit.is_none() && zero_size && unregistered
}

fn discard_pending_fresh_if_empty(panel: &mut ShellPanelRecord, res: &Result<usize, GpuError>) {
    if panel.pending_commit.is_none() && !matches!(res, Ok(n) if *n > 0) {
        panel.freshness.discard_pending();
    }
}

fn flush_desktop_backing_and_atlas(
    panel: &mut ShellPanelRecord,
    panel_host: &mut MemfdPanelHost,
    encoder: &mut wgpu::CommandEncoder,
) {
    let Some(ref mut desktop) = panel.desktop else {
        return;
    };
    if desktop.clear_backing_pending && panel_host.clear_panel_backing(panel.id, encoder) {
        desktop.clear_backing_pending = false;
    }
    if desktop.atlas_resync_pending && panel_host.invalidate_panel_atlases(panel.id) {
        desktop.atlas_resync_pending = false;
    }
}

fn sync_shell_panel_record(
    panel: &mut ShellPanelRecord,
    panel_host: &mut MemfdPanelHost,
    encoder: &mut wgpu::CommandEncoder,
    deferred: &mut Vec<(PanelId, u32, u32)>,
) -> Result<(usize, bool), GpuError> {
    // A discarded encoder must never release the previous protected texture.
    panel.protection.finish(false);
    flush_desktop_backing_and_atlas(panel, panel_host, encoder);
    if panel.role == PanelRole::Desktop {
        return Ok((0, false));
    }
    if !panel.visible && panel.pending_commit.is_none() {
        if panel.pending_ring.is_some() && panel_host.panel(panel.id).is_some() {
            attach_pending_ring(panel, panel_host);
        }
        return Ok((0, false));
    }
    let res = sync_single_memfd_target(panel, panel_host, encoder, deferred);
    discard_pending_fresh_if_empty(panel, &res);
    let encoded = res?;
    if encoded == 0 {
        return Ok((0, false));
    }
    panel.protection.encoded();
    let revealed = panel.freshness.mark_encoded() && panel.visible;
    Ok((encoded, revealed))
}

pub(super) fn sync_shell_panel_records(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    encoder: &mut wgpu::CommandEncoder,
    deferred: &mut Vec<(PanelId, u32, u32)>,
) -> Result<usize, GpuError> {
    let mut dirty = 0_usize;
    let mut revealed = false;
    for panel in state.shell.panels_mut() {
        let (encoded, panel_revealed) =
            sync_shell_panel_record(panel, panel_host, encoder, deferred)?;
        dirty += encoded;
        revealed |= panel_revealed;
    }
    if revealed {
        state.bump_structure();
    }
    Ok(dirty)
}

fn sync_rune_surface_records(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    encoder: &mut wgpu::CommandEncoder,
    deferred: &mut Vec<(PanelId, u32, u32)>,
) -> Result<usize, GpuError> {
    let mut dirty = 0_usize;
    for record in state.rune_surfaces.surfaces_mut() {
        if should_skip_rune_surface(record, panel_host) {
            continue;
        }
        dirty += sync_single_memfd_target(record, panel_host, encoder, deferred)?;
    }
    Ok(dirty)
}

fn queue_deferred_frame_dones(
    state: &mut KylverState,
    deferred_shell: Vec<(PanelId, u32, u32)>,
    deferred_rune: Vec<(PanelId, u32, u32)>,
) {
    for (panel_id, slot_idx, frame_seq) in deferred_shell {
        state.shell.queue_frame_done(panel_id, slot_idx, frame_seq);
    }
    for (panel_id, slot_idx, frame_seq) in deferred_rune {
        state
            .rune_surfaces
            .queue_frame_done(panel_id, slot_idx, frame_seq);
    }
}

impl StageBSceneHost {
    fn evict_removed_panels(&mut self, state: &mut KylverState, panel_host: &mut MemfdPanelHost) {
        self.backdrop_prune_scratch.removed_panels.clear();
        let removed_ids = state
            .shell
            .take_removed_panel_ids()
            .into_iter()
            .chain(state.rune_surfaces.take_removed_panel_ids());
        for removed_id in removed_ids {
            self.backdrop_prune_scratch.removed_panels.push(removed_id);
            let _ = panel_host.unregister_panel(removed_id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ShellPanel(removed_id));
            let evicted_backdrops = self
                .backdrop_blur
                .retain_cached_panels(|key| key.panel_id != removed_id.0);
            for key in evicted_backdrops {
                let _ = self
                    .compositor
                    .evict_texture(SceneTextureKey::CachedBackdrop(key));
            }
        }
    }

    pub(super) fn sync_and_encode_shell_panels(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        pass: (&mut wgpu::CommandEncoder, Option<OutputId>),
    ) -> Result<usize, GpuError> {
        let (encoder, desktop_output) = pass;
        let _ = state.rune_surfaces.prune_dead_surfaces();
        self.evict_removed_panels(state, panel_host);

        let mut deferred_shell: Vec<(PanelId, u32, u32)> = Vec::new();
        let mut deferred_rune: Vec<(PanelId, u32, u32)> = Vec::new();
        let shell_res = sync_shell_panel_records(state, panel_host, encoder, &mut deferred_shell);
        let combined_res = match shell_res {
            Ok(a) => sync_rune_surface_records(state, panel_host, encoder, &mut deferred_rune)
                .map(|b| a + b),
            Err(err) => Err(err),
        };

        // Always flush/queue deferred `frame_done` acknowledgements collected before any error so
        // earlier panels/surfaces whose `pending_commit` was consumed are never stalled.
        queue_deferred_frame_dones(state, deferred_shell, deferred_rune);

        let mut dirty_encoded = match combined_res {
            Ok(total) => total,
            Err(_) => {
                state.shell.flush_frame_dones();
                state.rune_surfaces.flush_frame_dones();
                return Err(GpuError::DeviceLost);
            }
        };

        // Also encode any commits queued directly on `panel_host` outside `state.shell`.
        match panel_host.encode_dirty_panels(encoder) {
            Ok(extra) => dirty_encoded += extra,
            Err(GpuError::DeviceLost) => {
                state.shell.flush_frame_dones();
                state.rune_surfaces.flush_frame_dones();
                return Err(GpuError::DeviceLost);
            }
            Err(err) => {
                warn!(error = %err, "skipping directly-queued dirty panel error");
            }
        }

        if let Some(output_id) = desktop_output {
            dirty_encoded +=
                self.encode_desktop_mesh_panels(state, panel_host, (encoder, output_id))?;
        }
        Ok(dirty_encoded)
    }

    fn encode_desktop_mesh_panels(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target: (&mut wgpu::CommandEncoder, OutputId),
    ) -> Result<usize, GpuError> {
        let (encoder, output_id) = target;
        self.desktop_mesh.begin_frame();
        let mut encoded_count = 0_usize;
        let mut deferred = Vec::new();
        let mut device_lost = false;
        let multi_output = state.core.outputs().len() > 1;
        let focused_output = state.core.focused_output();
        let core_output = state.core.output(output_id).cloned();
        for panel in state.shell.panels_mut() {
            if panel.role != PanelRole::Desktop || !panel.visible {
                continue;
            }
            if multi_output
                && !panel_matches_output(panel, (output_id, core_output.as_ref(), focused_output))
            {
                continue;
            }
            match encode_single_desktop_panel(
                panel,
                (panel_host, &mut self.desktop_mesh),
                encoder,
                &mut deferred,
            ) {
                Ok(encoded) => encoded_count += usize::from(encoded),
                Err(GpuError::DeviceLost) => {
                    device_lost = true;
                    break;
                }
                Err(err) => {
                    warn!(panel = %panel.id, error = %err, "skipping desktop panel encode error");
                }
            }
        }
        queue_deferred_frame_dones(state, deferred, Vec::new());
        if device_lost {
            state.shell.flush_frame_dones();
            return Err(GpuError::DeviceLost);
        }
        Ok(encoded_count)
    }
}

fn desktop_panel_needs_render(panel: &ShellPanelRecord) -> bool {
    let has_commit = panel.pending_commit.is_some();
    panel
        .desktop
        .as_ref()
        .is_some_and(|d| d.retained.is_some() && (d.needs_render || has_commit))
}

fn ack_optional_commit(
    panel: &ShellPanelRecord,
    superseded: &[FrameCommitMeta],
    commit: Option<&FrameCommitMeta>,
    deferred: Option<&mut Vec<(PanelId, u32, u32)>>,
) {
    if let Some(c) = commit {
        ack_commit_batch(panel, superseded, c, deferred);
    }
}

fn encode_single_desktop_panel(
    panel: &mut ShellPanelRecord,
    hosts: (&mut MemfdPanelHost, &mut kylver_gpu::DesktopMeshHost),
    encoder: &mut wgpu::CommandEncoder,
    deferred: &mut Vec<(PanelId, u32, u32)>,
) -> Result<bool, GpuError> {
    let (panel_host, mesh_host) = hosts;
    if !desktop_panel_needs_render(panel) || !ensure_registered_or_resized(panel, panel_host)? {
        return Ok(false);
    }
    attach_pending_ring(panel, panel_host);
    let commit = panel.pending_commit.take();
    let superseded = commit
        .as_ref()
        .map_or_else(Vec::new, |_| queue_superseded_commits(panel, panel_host));
    let Some(plane) = panel.desktop.as_ref().and_then(|d| d.retained.as_ref()) else {
        ack_optional_commit(panel, &superseded, commit.as_ref(), None);
        return Ok(false);
    };
    let req = kylver_gpu::DesktopPanelEncodeReq {
        panel_id: panel.id,
        commit: commit.as_ref(),
        plane,
    };
    match panel_host.encode_desktop_panel(req, mesh_host, encoder) {
        Ok(ok) => {
            if let Some(ref c) = commit {
                panel.last_frame_seq = Some(c.frame_seq);
            }
            ack_optional_commit(panel, &superseded, commit.as_ref(), Some(deferred));
            if ok && let Some(ref mut desktop) = panel.desktop {
                desktop.needs_render = false;
            }
            Ok(ok)
        }
        Err(err) => {
            ack_optional_commit(panel, &superseded, commit.as_ref(), None);
            Err(err)
        }
    }
}

fn panel_matches_output(
    panel: &ShellPanelRecord,
    target: (OutputId, Option<&OutputCoreState>, OutputId),
) -> bool {
    let (output_id, core_output, focused_output) = target;
    if let Some(eid) = panel.effective_output_id() {
        return eid == output_id;
    }
    match panel.output_name.as_deref() {
        Some(pname) => core_output.is_some_and(|out| out.name == pname),
        None => focused_output == output_id,
    }
}

pub(super) fn panel_belongs_to_output(
    panel: &ShellPanelRecord,
    state: &KylverState,
    output_id: OutputId,
    core_output: Option<&OutputCoreState>,
) -> bool {
    if state.core.outputs().len() <= 1 {
        return true;
    }
    panel_matches_output(panel, (output_id, core_output, state.core.focused_output()))
}

fn is_capture_ui_panel(panel: &ShellPanelRecord) -> bool {
    matches!(
        panel.panel_key.as_str(),
        CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
    )
}

fn is_private_desktop_panel(panel: &ShellPanelRecord) -> bool {
    panel.role == PanelRole::Desktop
        && panel
            .desktop
            .as_ref()
            .is_some_and(crate::shell_protocol::DesktopPanelState::has_private_widgets)
}

fn panel_hidden_by_fullscreen(panel: &ShellPanelRecord, has_fullscreen: bool) -> bool {
    let covered_layer = panel.role == PanelRole::Desktop
        || matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top);
    has_fullscreen && covered_layer
}

fn panel_hidden_in_capture(panel: &ShellPanelRecord, exclude_capture_ui: bool) -> bool {
    if !exclude_capture_ui {
        return false;
    }
    is_private_desktop_panel(panel) || panel.protection.blocked() || is_capture_ui_panel(panel)
}

fn should_skip_panel(
    panel: &ShellPanelRecord,
    state: &KylverState,
    filter: &PanelOutputFilter<'_>,
) -> bool {
    if filter.multi_output
        && !panel_belongs_to_output(panel, state, filter.output_id, filter.core_output)
    {
        return true;
    }
    panel.freshness.is_awaiting()
        || panel_hidden_by_fullscreen(panel, filter.has_fullscreen)
        || panel_hidden_in_capture(panel, filter.exclude_capture_ui)
}

pub(super) fn collect_visible_panel_draws_for_output(
    state: &KylverState,
    panel_host: &MemfdPanelHost,
    tokens: &SemanticTokens,
    filter: &PanelOutputFilter<'_>,
) -> Vec<PanelDrawSpec> {
    if filter.isolating_window {
        return Vec::new();
    }

    // Reverse front-to-back order to get deterministic back-to-front painter's order.
    let mut panels_btf = state.shell.visible_panels_front_to_back();
    panels_btf.reverse();

    let mut out = Vec::with_capacity(panels_btf.len());
    for panel in panels_btf {
        if should_skip_panel(panel, state, filter) {
            continue;
        }
        let Some(host_surface) = panel_host.panel(panel.id) else {
            continue;
        };
        if host_surface.texture_view().is_none() {
            continue;
        }

        let glass = host_surface.glass_spec();
        let effective_glass = if glass.blur_px > 0 || glass.opacity_u8 != u8::MAX {
            glass
        } else {
            panel.last_glass
        };

        out.push(build_panel_draw_spec(
            panel,
            effective_glass,
            tokens,
            filter.logical_output_size,
        ));
    }

    out
}

const MAX_PANEL_BLUR_REGIONS: usize = 16;

enum CommittedInputRegion {
    Unset,
    Explicit(Vec<(i32, i32, i32, i32)>),
}

fn extract_committed_input_region(panel: &ShellPanelRecord) -> CommittedInputRegion {
    with_states(&panel.surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let Some(region) = guard.current().input_region.as_ref() else {
            return CommittedInputRegion::Unset;
        };
        let rects = region
            .rects
            .iter()
            .filter_map(|(kind, r)| {
                let positive = r.size.w > 0 && r.size.h > 0;
                (matches!(kind, RectangleKind::Add) && positive)
                    .then_some((r.loc.x, r.loc.y, r.size.w, r.size.h))
            })
            .collect();
        CommittedInputRegion::Explicit(rects)
    })
}

struct BlurRectSpec {
    rect: Rect,
    corner_radius_override: Option<f32>,
}

struct BlurRegionContext<'a> {
    effective_glass: PanelGlassSpec,
    tokens: &'a SemanticTokens,
    logical_output_size: (u32, u32),
}

fn clamp_panel_local_rect(panel: &ShellPanelRecord, local: (i32, i32, i32, i32)) -> Option<Rect> {
    let (local_x, local_y, local_w, local_h) = local;
    let x0 = panel
        .geometry
        .x
        .saturating_add(local_x)
        .max(panel.geometry.x);
    let y0 = panel
        .geometry
        .y
        .saturating_add(local_y)
        .max(panel.geometry.y);
    let max_x = panel.geometry.x.saturating_add(panel.geometry.width as i32);
    let max_y = panel
        .geometry
        .y
        .saturating_add(panel.geometry.height as i32);
    let x1 = panel
        .geometry
        .x
        .saturating_add(local_x)
        .saturating_add(local_w)
        .min(max_x);
    let y1 = panel
        .geometry
        .y
        .saturating_add(local_y)
        .saturating_add(local_h)
        .min(max_y);
    (x1 > x0 && y1 > y0)
        .then(|| Rect::new(x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32))
}

const FULL_OUTPUT_ROUNDING_TOLERANCE: u32 = 1;

fn rect_covers_output(rect: Rect, logical_output_size: (u32, u32)) -> bool {
    let min_w = logical_output_size
        .0
        .saturating_sub(FULL_OUTPUT_ROUNDING_TOLERANCE)
        .max(1) as f32;
    let min_h = logical_output_size
        .1
        .saturating_sub(FULL_OUTPUT_ROUNDING_TOLERANCE)
        .max(1) as f32;
    rect.width >= min_w && rect.height >= min_h
}

fn is_full_output_geometry(panel: &ShellPanelRecord, logical_output_size: (u32, u32)) -> bool {
    rect_covers_output(panel_geometry_rect(panel), logical_output_size)
}

fn union_rects(rects: &[Rect]) -> Option<Rect> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for r in rects {
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.width);
        max_y = max_y.max(r.y + r.height);
    }
    (min_x < max_x && min_y < max_y).then(|| Rect::new(min_x, min_y, max_x - min_x, max_y - min_y))
}

fn resolve_input_region_blur_rects(
    panel: &ShellPanelRecord,
    raw_rects: &[(i32, i32, i32, i32)],
    logical_output_size: (u32, u32),
) -> Vec<Rect> {
    let clamped: Vec<Rect> = raw_rects
        .iter()
        .filter_map(|&local| clamp_panel_local_rect(panel, local))
        .collect();
    if clamped.is_empty() {
        return Vec::new();
    }
    if panel.role == PanelRole::Bar {
        return union_rects(&clamped).into_iter().collect();
    }
    // Non-bar full-output input rects are click-catchers, never chrome cards.
    let filtered: Vec<Rect> = clamped
        .into_iter()
        .filter(|&r| !rect_covers_output(r, logical_output_size))
        .collect();
    if filtered.len() <= MAX_PANEL_BLUR_REGIONS {
        return filtered;
    }
    union_rects(&filtered)
        .filter(|&r| !rect_covers_output(r, logical_output_size))
        .into_iter()
        .collect()
}

fn resolve_custom_blur_rect(
    panel: &ShellPanelRecord,
    logical_output_size: (u32, u32),
    custom: (i32, i32, u32, u32, u32),
) -> Vec<BlurRectSpec> {
    let (cx, cy, cw, ch, cr) = custom;
    if cw == 0 || ch == 0 {
        return Vec::new();
    }
    let local = (
        cx,
        cy,
        i32::try_from(cw).unwrap_or(i32::MAX),
        i32::try_from(ch).unwrap_or(i32::MAX),
    );
    clamp_panel_local_rect(panel, local)
        .filter(|&rect| {
            panel.role == PanelRole::Bar || !rect_covers_output(rect, logical_output_size)
        })
        .map(|rect| BlurRectSpec {
            rect,
            corner_radius_override: Some(cr as f32),
        })
        .into_iter()
        .collect()
}

fn resolve_panel_blur_rects(
    panel: &ShellPanelRecord,
    logical_output_size: (u32, u32),
    custom_override: Option<(i32, i32, u32, u32, u32)>,
) -> Vec<BlurRectSpec> {
    if panel.role == PanelRole::Desktop {
        return Vec::new();
    }
    let custom = custom_override.or_else(|| {
        panel
            .custom_blur_rect
            .map(|c| (c.x, c.y, c.width, c.height, c.corner_radius_px))
    });
    if let Some(custom) = custom {
        return resolve_custom_blur_rect(panel, logical_output_size, custom);
    }

    match extract_committed_input_region(panel) {
        CommittedInputRegion::Explicit(raw_rects) => {
            resolve_input_region_blur_rects(panel, &raw_rects, logical_output_size)
                .into_iter()
                .map(|rect| BlurRectSpec {
                    rect,
                    corner_radius_override: None,
                })
                .collect()
        }
        CommittedInputRegion::Unset => {
            // Full-output non-bar overlays without an explicit blur or input region must never
            // blur the desktop behind them.
            if panel.role != PanelRole::Bar && is_full_output_geometry(panel, logical_output_size) {
                return Vec::new();
            }
            if panel.geometry.width == 0 || panel.geometry.height == 0 {
                return Vec::new();
            }
            vec![BlurRectSpec {
                rect: panel_geometry_rect(panel),
                corner_radius_override: None,
            }]
        }
    }
}

fn panel_wants_shadow(
    panel: &ShellPanelRecord,
    is_fullscreen_panel: bool,
    is_full_width_bar: bool,
) -> bool {
    // The dock paints the selected window style's shadows into its own frame.
    if panel.panel_key.starts_with("dock:") || panel.role == PanelRole::Desktop {
        return false;
    }
    let floating_layer = matches!(panel.layer, PanelLayer::Top | PanelLayer::Overlay);
    let not_edge_spanning = !is_fullscreen_panel && !is_full_width_bar;
    floating_layer && not_edge_spanning && !is_capture_ui_panel(panel)
}

fn default_panel_corner_radius(panel: &ShellPanelRecord, tokens: &SemanticTokens) -> f32 {
    if panel.role == PanelRole::Notification {
        tokens.scaled_radius(12.0)
    } else {
        tokens.scaled_radius(tokens.base_radius * 2.0)
    }
}

fn build_single_blur_region(
    panel: &ShellPanelRecord,
    spec: BlurRectSpec,
    ctx: &BlurRegionContext<'_>,
) -> BackdropBlurRegion {
    let spans_axis = spec.rect.width >= ctx.logical_output_size.0 as f32
        || spec.rect.height >= ctx.logical_output_size.1 as f32;
    let is_full_width_bar = panel.role == PanelRole::Bar && spans_axis;
    let is_fullscreen_panel = rect_covers_output(spec.rect, ctx.logical_output_size);

    let corner_radius_px = if is_fullscreen_panel {
        0.0
    } else if let Some(radius) = spec.corner_radius_override {
        radius
    } else if is_full_width_bar {
        0.0
    } else {
        default_panel_corner_radius(panel, ctx.tokens)
    };

    let base_tint = match panel.layer {
        PanelLayer::Bar => ctx.tokens.surface.bar,
        PanelLayer::Top | PanelLayer::Overlay => ctx.tokens.surface.overlay,
        PanelLayer::Background | PanelLayer::Bottom => ctx.tokens.surface.raised,
        _ => ctx.tokens.surface.overlay,
    };
    let surface_opacity = ctx.tokens.transparency.effective_surface_opacity();
    let glass_tint_alpha = (1.0 - surface_opacity).clamp(0.08, 0.35);
    let tint = Rgba {
        r: base_tint.r,
        g: base_tint.g,
        b: base_tint.b,
        a: glass_tint_alpha,
    };

    let wants_shadow = panel_wants_shadow(panel, is_fullscreen_panel, is_full_width_bar);
    let shadow_alpha = if wants_shadow { 0.38 } else { 0.0 };
    let shadow_color = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: shadow_alpha,
    };
    let mut effects = ctx.tokens.effects;
    if !wants_shadow {
        effects.shadow_blur = 0.0;
    }

    BackdropBlurRegion::from_tokens(
        spec.rect,
        corner_radius_px,
        ctx.effective_glass,
        &ctx.tokens.transparency,
        &effects,
        tint,
        shadow_color,
    )
}

pub(super) fn build_panel_draw_spec(
    panel: &ShellPanelRecord,
    effective_glass: PanelGlassSpec,
    tokens: &SemanticTokens,
    logical_output_size: (u32, u32),
) -> PanelDrawSpec {
    let ctx = BlurRegionContext {
        effective_glass,
        tokens,
        logical_output_size,
    };
    build_panel_draw_spec_inner(panel, &ctx, None)
}

#[cfg(test)]
pub(super) fn build_panel_draw_spec_with_custom_blur_for_test(
    panel: &ShellPanelRecord,
    effective_glass: PanelGlassSpec,
    tokens: &SemanticTokens,
    logical_output_size: (u32, u32),
    custom_blur: (i32, i32, u32, u32, u32),
) -> PanelDrawSpec {
    let ctx = BlurRegionContext {
        effective_glass,
        tokens,
        logical_output_size,
    };
    build_panel_draw_spec_inner(panel, &ctx, Some(custom_blur))
}

fn build_panel_draw_spec_inner(
    panel: &ShellPanelRecord,
    ctx: &BlurRegionContext<'_>,
    custom_override: Option<(i32, i32, u32, u32, u32)>,
) -> PanelDrawSpec {
    let rect = panel_geometry_rect(panel);
    let blur_regions = resolve_panel_blur_rects(panel, ctx.logical_output_size, custom_override)
        .into_iter()
        .map(|spec| build_single_blur_region(panel, spec, ctx))
        .collect();

    let (desktop_sample_rev, desktop_damage_rects) = panel
        .desktop
        .as_ref()
        .map_or((0, Vec::new()), |d| (d.sample_revision(), d.damage_rects()));
    PanelDrawSpec {
        panel_id: panel.id,
        layer: panel.paint_layer(),
        rect,
        blur_regions,
        desktop_sample_rev,
        desktop_damage_rects,
    }
}

pub(super) fn panel_geometry_rect(panel: &ShellPanelRecord) -> Rect {
    Rect::new(
        panel.geometry.x as f32,
        panel.geometry.y as f32,
        panel.geometry.width as f32,
        panel.geometry.height as f32,
    )
}
