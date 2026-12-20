// SPDX-License-Identifier: MIT

//! Out-of-process `kylver-shell` panel and `kylver_rune_surface_v1` memfd synchronization and draw specs.

use kylver_core::{OutputCoreState, OutputId, Rect};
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
    pub(super) blur_region: BackdropBlurRegion,
}

/// Output-scoped context for filtering visible shell panels.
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

/// Unified mutable view over either a [`ShellPanelRecord`] or [`RuneSurfaceRecord`] for shared
/// `MemfdPanelHost` registration, resize, ring attach, and commit ingestion.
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
    if let Some(ring) = target.take_pending_ring()
        && let Err(err) = panel_host.attach_ring(id, ring)
    {
        warn!(
            panel = %id,
            kind = target.kind_label(),
            error = %err,
            "failed to attach memfd ring on Stage B MemfdPanelHost"
        );
    }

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

fn sync_shell_panel_records(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    encoder: &mut wgpu::CommandEncoder,
    deferred: &mut Vec<(PanelId, u32, u32)>,
) -> Result<usize, GpuError> {
    let mut dirty = 0_usize;
    for panel in state.shell.panels_mut() {
        if !panel.visible && panel.pending_commit.is_none() {
            continue;
        }
        dirty += sync_single_memfd_target(panel, panel_host, encoder, deferred)?;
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
        let removed_ids = state
            .shell
            .take_removed_panel_ids()
            .into_iter()
            .chain(state.rune_surfaces.take_removed_panel_ids());
        for removed_id in removed_ids {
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
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<usize, GpuError> {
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

        Ok(dirty_encoded)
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
    if let Some(eid) = panel.effective_output_id() {
        return eid == output_id;
    }
    match panel.output_name.as_deref() {
        Some(pname) => core_output.is_some_and(|out| out.name == pname),
        None => state.core.focused_output() == output_id,
    }
}

fn is_capture_ui_panel(panel: &ShellPanelRecord) -> bool {
    matches!(
        panel.panel_key.as_str(),
        CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
    )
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
    let hidden_by_fullscreen =
        filter.has_fullscreen && matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top);
    hidden_by_fullscreen || (filter.exclude_capture_ui && is_capture_ui_panel(panel))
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

fn extract_input_region_bounds(panel: &ShellPanelRecord) -> Option<(i32, i32, i32, i32)> {
    with_states(&panel.surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let region = guard.current().input_region.as_ref()?;
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for (kind, r) in &region.rects {
            let positive = r.size.w > 0 && r.size.h > 0;
            if !matches!(kind, RectangleKind::Add) || !positive {
                continue;
            }
            min_x = min_x.min(r.loc.x);
            min_y = min_y.min(r.loc.y);
            max_x = max_x.max(r.loc.x.saturating_add(r.size.w));
            max_y = max_y.max(r.loc.y.saturating_add(r.size.h));
        }
        (min_x < max_x && min_y < max_y).then_some((min_x, min_y, max_x - min_x, max_y - min_y))
    })
}

/// Resolves the visible bar chrome rectangle for a `PanelRole::Bar` surface's backdrop blur.
///
/// When a status bar expands `panel.geometry` to carry transparent shadow/glow bleed margins,
/// `kylver-shell` commits a `wl_surface.set_input_region` bounding strictly the visible bar strip.
/// Translating the union of positive `RectangleKind::Add` rects in that committed input region by
/// `(panel.geometry.x, panel.geometry.y)` (clamped to `panel.geometry`) keeps compositor frosted
/// glass strictly behind the bar pill instead of blurring the shadow bleed area, and preserves
/// rounded corners on floating Glassy bars whose expanded bleed reaches full output width.
fn clamp_panel_local_rect(
    panel: &ShellPanelRecord,
    local_x: i32,
    local_y: i32,
    local_w: i32,
    local_h: i32,
) -> Option<Rect> {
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

pub(super) fn bar_chrome_blur_rect(panel: &ShellPanelRecord) -> Rect {
    let full = panel_geometry_rect(panel);
    if panel.role != PanelRole::Bar {
        return full;
    }
    let Some((lx, ly, lw, lh)) = extract_input_region_bounds(panel) else {
        return full;
    };
    clamp_panel_local_rect(panel, lx, ly, lw, lh).unwrap_or(full)
}

fn panel_wants_shadow(
    panel: &ShellPanelRecord,
    is_fullscreen_panel: bool,
    is_full_width_bar: bool,
) -> bool {
    let floating_layer = matches!(panel.layer, PanelLayer::Top | PanelLayer::Overlay);
    let not_edge_spanning = !is_fullscreen_panel && !is_full_width_bar;
    floating_layer && not_edge_spanning && !is_capture_ui_panel(panel)
}

fn resolve_panel_blur_rect(
    panel: &ShellPanelRecord,
    custom_override: Option<(i32, i32, u32, u32, u32)>,
) -> (Rect, Option<f32>) {
    let custom = custom_override.or_else(|| {
        panel
            .custom_blur_rect
            .map(|c| (c.x, c.y, c.width, c.height, c.corner_radius_px))
    });
    if let Some((cx, cy, cw, ch, cr)) = custom
        && cw > 0
        && ch > 0
        && let Some(clamped) = clamp_panel_local_rect(
            panel,
            cx,
            cy,
            i32::try_from(cw).unwrap_or(i32::MAX),
            i32::try_from(ch).unwrap_or(i32::MAX),
        )
    {
        return (clamped, Some(cr as f32));
    }
    (bar_chrome_blur_rect(panel), None)
}

pub(super) fn build_panel_draw_spec(
    panel: &ShellPanelRecord,
    effective_glass: PanelGlassSpec,
    tokens: &SemanticTokens,
    logical_output_size: (u32, u32),
) -> PanelDrawSpec {
    build_panel_draw_spec_inner(panel, effective_glass, tokens, logical_output_size, None)
}

#[cfg(test)]
pub(super) fn build_panel_draw_spec_with_custom_blur_for_test(
    panel: &ShellPanelRecord,
    effective_glass: PanelGlassSpec,
    tokens: &SemanticTokens,
    logical_output_size: (u32, u32),
    custom_blur: (i32, i32, u32, u32, u32),
) -> PanelDrawSpec {
    build_panel_draw_spec_inner(
        panel,
        effective_glass,
        tokens,
        logical_output_size,
        Some(custom_blur),
    )
}

fn build_panel_draw_spec_inner(
    panel: &ShellPanelRecord,
    effective_glass: PanelGlassSpec,
    tokens: &SemanticTokens,
    logical_output_size: (u32, u32),
    custom_override: Option<(i32, i32, u32, u32, u32)>,
) -> PanelDrawSpec {
    let rect = panel_geometry_rect(panel);
    let (blur_rect, custom_corner_radius) = resolve_panel_blur_rect(panel, custom_override);
    let eval_w = if custom_corner_radius.is_some() {
        blur_rect.width
    } else {
        panel.geometry.width as f32
    };
    let eval_h = if custom_corner_radius.is_some() {
        blur_rect.height
    } else {
        panel.geometry.height as f32
    };

    let spans_axis = blur_rect.width >= logical_output_size.0 as f32
        || blur_rect.height >= logical_output_size.1 as f32;
    let is_full_width_bar = panel.role == PanelRole::Bar && spans_axis;
    let is_fullscreen_panel =
        eval_w >= logical_output_size.0 as f32 && eval_h >= logical_output_size.1 as f32;

    let corner_radius_px = if let Some(radius) = custom_corner_radius {
        radius
    } else if is_full_width_bar || is_fullscreen_panel {
        0.0
    } else {
        tokens.scaled_radius(tokens.base_radius * 2.0)
    };

    let base_tint = match panel.layer {
        PanelLayer::Bar => tokens.surface.bar,
        PanelLayer::Top | PanelLayer::Overlay => tokens.surface.overlay,
        PanelLayer::Background | PanelLayer::Bottom => tokens.surface.raised,
        _ => tokens.surface.overlay,
    };
    let glass_tint_alpha = (1.0 - tokens.transparency.surface_opacity).clamp(0.08, 0.35);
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
    let mut effects = tokens.effects;
    if !wants_shadow {
        effects.shadow_blur = 0.0;
    }

    let blur_region = BackdropBlurRegion::from_tokens(
        blur_rect,
        corner_radius_px,
        effective_glass,
        &tokens.transparency,
        &effects,
        tint,
        shadow_color,
    );

    PanelDrawSpec {
        panel_id: panel.id,
        layer: panel.paint_layer(),
        rect,
        blur_region,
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
