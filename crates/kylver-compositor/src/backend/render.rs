//! Shared 1:1 native-pixel scene construction, clip/pad geometry, zero-copy resize crossfade,
//! out-of-process `kylver-shell` panel synchronization (`MemfdPanelHost`), and software cursor
//! sprite generation used by both the nested (`winit`) and bare-metal TTY (`drm`) backends.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use kylver_core::{Size, WindowId};
use kylver_gpu::{
    ExportedDmabuf, GpuError, MemfdPanelHost, PanelId, PanelRenderOutput, VulkanHostContext,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;
use kylver_tokens::SemanticTokens;
use smithay::{
    backend::{
        allocator::{
            Fourcc, Modifier,
            dmabuf::{Dmabuf, DmabufFlags},
        },
        renderer::{
            Color32F, ImportAll, ImportDma, ImportMem, Renderer, Texture,
            element::{
                Id, Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorRenderElement,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
                texture::{TextureBuffer, TextureRenderBuffer, TextureRenderElement},
                utils::{CropRenderElement, RescaleRenderElement},
            },
            gles::{GlesRenderer, GlesTexture},
            utils::{CommitCounter, with_renderer_surface_state},
        },
    },
    desktop::PopupManager,
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::Resource,
    render_elements,
    utils::{Buffer as BufferCoord, IsAlive, Physical, Rectangle, Scale, Transform},
    wayland::compositor::with_states,
};
use tracing::warn;

use crate::{
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    state::{KylverState, window_geometry_offset},
    xwayland::ManagedWindow,
};

/// Compositor background clear color (dark slate matching `kylver-tokens`).
pub const BG_COLOR: Color32F = Color32F::new(0.06, 0.07, 0.10, 1.0);

const FOCUSED_BORDER: Color32F = Color32F::new(0.45, 0.67, 1.0, 1.0);
const UNFOCUSED_BORDER: Color32F = Color32F::new(0.22, 0.26, 0.34, 1.0);
const GRABBED_BORDER: Color32F = Color32F::new(0.98, 0.78, 0.36, 1.0);
const DROP_TARGET_BORDER: Color32F = Color32F::new(0.38, 0.88, 0.62, 1.0);
const BORDER_WIDTH_PX: i32 = 2;
const ACTIVE_BORDER_WIDTH_PX: i32 = 3;

/// Duration of the Niri-style ease-out crossfade when a client commits a newly resized frame.
const RESIZE_CROSSFADE_DURATION: Duration = Duration::from_millis(120);

/// Software pointer cursor sprite width in pixels.
pub const CURSOR_WIDTH: i32 = 16;
/// Software pointer cursor sprite height in pixels.
pub const CURSOR_HEIGHT: i32 = 22;

render_elements! {
    /// Unified front-to-back render element enum consumed by `DrmCompositor` and nested drawing.
    pub KylverRenderElement<R> where R: ImportAll + ImportMem, R::TextureId: Texture + Clone + 'static;
    /// Software cursor overlay or RGBA8 panel buffer (out-of-process fallback).
    Memory = MemoryRenderBufferRenderElement<R>,
    /// Zero-copy imported DMA-BUF texture from `MemfdPanelHost` (`kylver-shell` panels).
    Texture = TextureRenderElement<R::TextureId>,
    /// Crisp outer window border strips, backdrop scrim, and exposed grow-pad strips.
    Solid = SolidColorRenderElement,
    /// Unclipped Wayland popups, X11 override-redirect menus/tooltips, and client cursors.
    Popup = WaylandSurfaceRenderElement<R>,
    /// Fading previous 1:1 client texture shown briefly across resize reflow transitions.
    Crossfade = CropRenderElement<RescaleRenderElement<TextureRenderElement<R::TextureId>>>,
    /// Live 1:1 Wayland client surface clipped cleanly to the animated window rect.
    Surface = CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<R>>>,
}

enum ShellPanelBacking {
    Dmabuf {
        buffer: TextureRenderBuffer<GlesTexture>,
        target_generation: u64,
    },
    Memory {
        buffer: MemoryRenderBuffer,
        width: u32,
        height: u32,
    },
}

struct WindowSnapshot {
    commit: CommitCounter,
    committed_size: Size,
    buffer: TextureBuffer<GlesTexture>,
}

struct ResizeCrossfade {
    old_buffer: TextureBuffer<GlesTexture>,
    started_at: Instant,
    duration: Duration,
}

/// Persistent per-window render bookkeeping shared across frames by both `nested` and `drm`
/// backends: stable element IDs for borders/pad strips, zero-copy resize crossfade snapshots, and
/// cached DMA-BUF / RGBA8 backings for out-of-process `kylver-shell` panels.
pub struct SceneRenderState {
    border_ids: HashMap<WindowId, [Id; 4]>,
    pad_ids: HashMap<WindowId, [Id; 2]>,
    snapshots: HashMap<WindowId, WindowSnapshot>,
    crossfades: HashMap<WindowId, ResizeCrossfade>,
    shell_panels: HashMap<PanelId, ShellPanelBacking>,
}

impl Default for SceneRenderState {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneRenderState {
    /// Creates an empty scene render state tracker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            border_ids: HashMap::new(),
            pad_ids: HashMap::new(),
            snapshots: HashMap::new(),
            crossfades: HashMap::new(),
            shell_panels: HashMap::new(),
        }
    }

    /// Removes any cached GPU/CPU texture backing for a destroyed out-of-process shell panel.
    pub fn remove_shell_panel(&mut self, id: PanelId) {
        self.shell_panels.remove(&id);
    }

    /// Clears all cached out-of-process shell panel backings (e.g. after `GPU_LOST` recovery).
    pub fn clear_shell_panels(&mut self) {
        self.shell_panels.clear();
    }

    fn has_shell_panel_backing(&self, id: PanelId) -> bool {
        self.shell_panels.contains_key(&id)
    }

    fn has_shell_panel_dmabuf_generation(&self, id: PanelId, generation: u64) -> bool {
        matches!(
            self.shell_panels.get(&id),
            Some(ShellPanelBacking::Dmabuf {
                target_generation,
                ..
            }) if *target_generation == generation
        )
    }

    fn mark_shell_panel_dmabuf_damaged(&mut self, id: PanelId) -> bool {
        if let Some(ShellPanelBacking::Dmabuf { buffer, .. }) = self.shell_panels.get_mut(&id) {
            let mut ctx = buffer.render();
            let _ = ctx.draw(
                |tex| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                    Ok(vec![Rectangle::from_size(tex.size())])
                },
            );
            true
        } else {
            false
        }
    }

    fn update_shell_panel_dmabuf(
        &mut self,
        id: PanelId,
        target_generation: u64,
        renderer: &GlesRenderer,
        texture: GlesTexture,
    ) {
        if let Some(ShellPanelBacking::Dmabuf {
            buffer,
            target_generation: cur_gen,
        }) = self.shell_panels.get_mut(&id)
        {
            buffer.update_from_texture(renderer, texture, 1, Transform::Normal, None);
            *cur_gen = target_generation;
            let mut ctx = buffer.render();
            let _ = ctx.draw(
                |tex| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                    Ok(vec![Rectangle::from_size(tex.size())])
                },
            );
        } else {
            let mut buffer =
                TextureRenderBuffer::from_texture(renderer, texture, 1, Transform::Normal, None);
            {
                let mut ctx = buffer.render();
                let _ = ctx.draw(
                    |tex| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                        Ok(vec![Rectangle::from_size(tex.size())])
                    },
                );
            }
            self.shell_panels.insert(
                id,
                ShellPanelBacking::Dmabuf {
                    buffer,
                    target_generation,
                },
            );
        }
    }

    fn set_shell_panel_pixels(&mut self, id: PanelId, width: u32, height: u32, rgba: &[u8]) {
        let w = i32::try_from(width.max(1)).unwrap_or(1);
        let h = i32::try_from(height.max(1)).unwrap_or(1);
        let needs_new = !matches!(
            self.shell_panels.get(&id),
            Some(ShellPanelBacking::Memory { .. })
        );
        if needs_new {
            let buffer =
                MemoryRenderBuffer::new(Fourcc::Abgr8888, (w, h), 1, Transform::Normal, None);
            self.shell_panels.insert(
                id,
                ShellPanelBacking::Memory {
                    buffer,
                    width: width.max(1),
                    height: height.max(1),
                },
            );
        }
        if let Some(ShellPanelBacking::Memory {
            buffer,
            width: cur_w,
            height: cur_h,
        }) = self.shell_panels.get_mut(&id)
        {
            let mut ctx = buffer.render();
            if *cur_w != width.max(1) || *cur_h != height.max(1) {
                ctx.resize((w, h));
                *cur_w = width.max(1);
                *cur_h = height.max(1);
            }
            let _ = ctx.draw(
                |dst| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                    let len = dst.len().min(rgba.len());
                    dst[..len].copy_from_slice(&rgba[..len]);
                    Ok(vec![Rectangle::from_size((w, h).into())])
                },
            );
        }
    }

    /// Returns `true` while any window has an in-flight resize texture crossfade.
    #[must_use]
    pub fn has_active_crossfades(&self) -> bool {
        !self.crossfades.is_empty()
    }

    fn prune_closed(&mut self, live: &HashSet<WindowId>) {
        self.border_ids.retain(|id, _| live.contains(id));
        self.pad_ids.retain(|id, _| live.contains(id));
        self.snapshots.retain(|id, _| live.contains(id));
        self.crossfades.retain(|id, _| live.contains(id));
    }

    fn snapshot_matches_commit(&self, win_id: WindowId, commit: CommitCounter, size: Size) -> bool {
        self.snapshots
            .get(&win_id)
            .is_some_and(|s| s.commit == commit && s.committed_size == size)
    }

    fn update_snapshot(
        &mut self,
        win_id: WindowId,
        commit: CommitCounter,
        committed_size: Size,
        buffer: TextureBuffer<GlesTexture>,
        now: Instant,
    ) {
        if let Some(prev) = self.snapshots.get(&win_id)
            && prev.committed_size != committed_size
            && prev.committed_size.width > 0
            && prev.committed_size.height > 0
            && committed_size.width > 0
            && committed_size.height > 0
        {
            self.crossfades.insert(
                win_id,
                ResizeCrossfade {
                    old_buffer: prev.buffer.clone(),
                    started_at: now,
                    duration: RESIZE_CROSSFADE_DURATION,
                },
            );
        }

        self.snapshots.insert(
            win_id,
            WindowSnapshot {
                commit,
                committed_size,
                buffer,
            },
        );
    }

    fn active_crossfade(
        &mut self,
        win_id: WindowId,
        now: Instant,
    ) -> Option<(&TextureBuffer<GlesTexture>, f32)> {
        let alpha = {
            let fade = self.crossfades.get(&win_id)?;
            crossfade_old_alpha(
                now.saturating_duration_since(fade.started_at),
                fade.duration,
            )
        };
        if alpha <= 0.001 {
            self.crossfades.remove(&win_id);
            return None;
        }
        self.crossfades.get(&win_id).map(|f| (&f.old_buffer, alpha))
    }
}

/// Computes the ease-out opacity (`1.0 -> 0.0`) of the previous 1:1 texture during a resize
/// crossfade transition.
#[must_use]
pub fn crossfade_old_alpha(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() || elapsed >= duration {
        return 0.0;
    }
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    let remaining = 1.0 - t;
    remaining * remaining
}

/// Computes up to two non-overlapping exposed backdrop pad rectangles (`[right_strip, bottom_strip]`)
/// between the 1:1 committed client buffer size and the animated window clip rect.
///
/// Shrinking yields `[None, None]` (cropped cleanly with zero pad). Growing yields only the
/// exposed strip(s) outside the committed client pixels, preserving translucent terminal alpha
/// over the already-painted region while seamlessly filling growing edges with `surface.canvas`.
#[must_use]
pub fn compute_pad_strips(
    clip: Rectangle<i32, Physical>,
    committed: Size,
    pose_scale: f32,
) -> [Option<Rectangle<i32, Physical>>; 2] {
    let vis_w = clip.size.w.max(0);
    let vis_h = clip.size.h.max(0);
    if vis_w == 0 || vis_h == 0 {
        return [None, None];
    }

    if committed.width <= 0 || committed.height <= 0 {
        return [Some(clip), None];
    }

    let scale = f64::from(pose_scale.max(0.05));
    let cw = (f64::from(committed.width) * scale).round() as i32;
    let ch = (f64::from(committed.height) * scale).round() as i32;
    let covered_w = cw.clamp(0, vis_w);
    let covered_h = ch.clamp(0, vis_h);

    let right_strip = if vis_w > covered_w {
        Some(Rectangle::<i32, Physical>::new(
            (clip.loc.x + covered_w, clip.loc.y).into(),
            (vis_w - covered_w, vis_h).into(),
        ))
    } else {
        None
    };

    let bottom_strip = if vis_h > covered_h && covered_w > 0 {
        Some(Rectangle::<i32, Physical>::new(
            (clip.loc.x, clip.loc.y + covered_h).into(),
            (covered_w, vis_h - covered_h).into(),
        ))
    } else {
        None
    };

    [right_strip, bottom_strip]
}

fn pad_canvas_color() -> Color32F {
    let c = SemanticTokens::dark_default().surface.base;
    Color32F::new(c.r, c.g, c.b, c.a)
}

/// Synchronizes pending out-of-process `kylver-shell` panel registrations, ring attachments,
/// resizes, and `commit_frame`s into [`MemfdPanelHost`], caches imported DMA-BUF textures in
/// `GlesRenderer` across frames (re-importing only when `target_generation` changes on allocation,
/// resize, or GPU reset), and queues `kylver_shell_panel_v1.frame_done` acknowledgements for the
/// backend to flush at frame presentation (VBlank on DRM / submit on nested).
///
/// Hidden panels with no pending commit are deferred lazily so unused full-screen overlays do not
/// allocate Vulkan render targets or Rune renderers until first shown.
///
/// Returns `true` if any panel texture was updated or removed.
pub fn sync_memfd_panels(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    scene: &mut SceneRenderState,
    renderer: &mut GlesRenderer,
) -> bool {
    let mut updated = false;

    for removed_id in state.shell.take_removed_panel_ids() {
        let _ = panel_host.unregister_panel(removed_id);
        scene.remove_shell_panel(removed_id);
        updated = true;
    }

    if panel_host.gpu_lost() {
        match panel_host.handle_gpu_reset() {
            Ok(()) => {
                scene.clear_shell_panels();
                state.shell.send_gpu_reset();
                updated = true;
            }
            Err(err) => {
                warn!(error = %err, "MemfdPanelHost GPU reset recovery failed");
                state.ack_headless_shell_frames();
                return updated;
            }
        }
    }

    let mut trigger_gpu_reset = false;
    let mut dmabuf_fallback_retry: Option<(PanelId, kylver_protocol::shm_ring::FrameCommitMeta)> =
        None;
    let mut deferred_frame_dones: Vec<(PanelId, u32, u32)> = Vec::new();
    for panel in state.shell.panels_mut() {
        // Defer GPU allocation and resize churn for hidden panels until they become visible or
        // actually submit a frame.
        if !panel.visible && panel.pending_commit.is_none() {
            continue;
        }

        let width = panel.geometry.width.max(1);
        let height = panel.geometry.height.max(1);

        if panel_host.panel(panel.id).is_none() {
            if let Err(err) = panel_host.register_panel(panel.id, &panel.panel_key, width, height) {
                if matches!(err, GpuError::DeviceLost) {
                    trigger_gpu_reset = true;
                }
                warn!(
                    panel = %panel.id,
                    key = %panel.panel_key,
                    error = %err,
                    "failed to register out-of-process shell panel on MemfdPanelHost"
                );
                if let Some(commit) = panel.pending_commit.take()
                    && panel.resource.is_alive()
                {
                    panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                }
                continue;
            }
        } else if panel_host
            .panel(panel.id)
            .is_some_and(|existing| existing.width() != width || existing.height() != height)
            && let Err(err) = panel_host.resize(panel.id, width, height)
        {
            if matches!(err, GpuError::DeviceLost) {
                trigger_gpu_reset = true;
            }
            warn!(panel = %panel.id, width, height, error = %err, "failed to resize shell panel");
        }

        if let Some(ring) = panel.pending_ring.take()
            && let Err(err) = panel_host.attach_ring(panel.id, ring)
        {
            warn!(panel = %panel.id, error = %err, "failed to attach memfd ring on MemfdPanelHost");
        }

        if let Some(commit) = panel.pending_commit.take() {
            match panel_host.ingest_commit(panel.id, &commit) {
                Ok(rendered) => {
                    let mut dmabuf_import_failed = false;
                    if let Some(surface) = panel_host.panel(panel.id) {
                        let target_gen = surface.target_generation();
                        if (rendered || !scene.has_shell_panel_backing(panel.id))
                            && let Some(output) = surface.output()
                        {
                            match output {
                                PanelRenderOutput::Dmabuf(exported) => {
                                    if scene.has_shell_panel_dmabuf_generation(panel.id, target_gen)
                                    {
                                        // Fast path: the Vulkan DMA-BUF image is unchanged; reuse
                                        // the cached `EGLImage` / `GlesTexture` and only mark
                                        // damage in-place (zero FD dups, zero EGL re-imports).
                                        if scene.mark_shell_panel_dmabuf_damaged(panel.id) {
                                            updated = true;
                                        }
                                    } else {
                                        match import_exported_dmabuf_texture(renderer, exported) {
                                            Ok(tex) => {
                                                scene.update_shell_panel_dmabuf(
                                                    panel.id, target_gen, renderer, tex,
                                                );
                                                updated = true;
                                            }
                                            Err(err) => {
                                                warn!(
                                                    panel = %panel.id,
                                                    error = %err,
                                                    "failed to import panel DMA-BUF into GlesRenderer; falling back to Offscreen RGBA8"
                                                );
                                                dmabuf_import_failed = true;
                                            }
                                        }
                                    }
                                }
                                PanelRenderOutput::Pixels {
                                    width: pw,
                                    height: ph,
                                    rgba,
                                } => {
                                    scene.set_shell_panel_pixels(panel.id, *pw, *ph, rgba);
                                    updated = true;
                                }
                            }
                        }
                    }
                    if dmabuf_import_failed && panel_host.prefers_dmabuf() {
                        dmabuf_fallback_retry = Some((panel.id, commit));
                        break;
                    }
                    panel.last_frame_seq = Some(commit.frame_seq);
                    if panel.visible {
                        deferred_frame_dones.push((panel.id, commit.slot_idx, commit.frame_seq));
                    } else if panel.resource.is_alive() {
                        panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                    }
                }
                Err(GpuError::DeviceLost) => {
                    trigger_gpu_reset = true;
                    if panel.resource.is_alive() {
                        panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                    }
                }
                Err(err) => {
                    warn!(
                        panel = %panel.id,
                        frame_seq = commit.frame_seq,
                        error = %err,
                        "failed to ingest out-of-process shell panel commit"
                    );
                    if panel.resource.is_alive() {
                        panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                    }
                }
            }
        }
    }

    for (panel_id, slot_idx, frame_seq) in deferred_frame_dones {
        state.shell.queue_frame_done(panel_id, slot_idx, frame_seq);
    }

    if let Some((retry_id, retry_commit)) = dmabuf_fallback_retry {
        if switch_panel_host_to_offscreen(state, panel_host, scene) {
            if let Ok(true) = panel_host.ingest_commit(retry_id, &retry_commit)
                && let Some(PanelRenderOutput::Pixels {
                    width: pw,
                    height: ph,
                    rgba,
                }) = panel_host.panel(retry_id).and_then(|p| p.output())
            {
                scene.set_shell_panel_pixels(retry_id, *pw, *ph, rgba);
                updated = true;
            }
            state.shell.send_gpu_reset();
        }
        if let Some(panel) = state.shell.panel_mut(retry_id) {
            panel.last_frame_seq = Some(retry_commit.frame_seq);
            if panel.resource.is_alive() {
                panel
                    .resource
                    .frame_done(retry_commit.slot_idx, retry_commit.frame_seq);
            }
        }
        // Acknowledge any remaining queued commits on other panels after switching hosts.
        state.ack_headless_shell_frames();
    } else if trigger_gpu_reset {
        match panel_host.handle_gpu_reset() {
            Ok(()) => {
                scene.clear_shell_panels();
                state.shell.send_gpu_reset();
                updated = true;
            }
            Err(err) => {
                warn!(error = %err, "MemfdPanelHost GPU reset recovery failed");
                state.ack_headless_shell_frames();
            }
        }
    }

    updated
}

fn switch_panel_host_to_offscreen(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    scene: &mut SceneRenderState,
) -> bool {
    let ctx = match VulkanHostContext::new().or_else(|_| VulkanHostContext::new_headless_fallback())
    {
        Ok(ctx) => ctx,
        Err(err) => {
            warn!(
                error = %err,
                "failed to create Offscreen VulkanHostContext fallback after DMA-BUF import failure"
            );
            return false;
        }
    };

    let mut offscreen_host = MemfdPanelHost::new_offscreen(ctx);
    for panel in state.shell.panels_mut() {
        if !panel.visible && panel.pending_commit.is_none() && panel_host.panel(panel.id).is_none()
        {
            continue;
        }
        let width = panel.geometry.width.max(1);
        let height = panel.geometry.height.max(1);
        if let Err(err) = offscreen_host.register_panel(panel.id, &panel.panel_key, width, height) {
            warn!(
                panel = %panel.id,
                error = %err,
                "failed to re-register shell panel on Offscreen MemfdPanelHost"
            );
            continue;
        }
        let ring = panel
            .pending_ring
            .take()
            .or_else(|| panel.reopen_ring_reader());
        if let Some(ring) = ring
            && let Err(err) = offscreen_host.attach_ring(panel.id, ring)
        {
            warn!(
                panel = %panel.id,
                error = %err,
                "failed to re-attach memfd ring on Offscreen MemfdPanelHost"
            );
        }
    }

    *panel_host = offscreen_host;
    scene.clear_shell_panels();
    true
}

fn import_exported_dmabuf_texture(
    renderer: &mut GlesRenderer,
    exported: &ExportedDmabuf,
) -> anyhow::Result<GlesTexture> {
    let cloned = exported
        .try_clone()
        .map_err(|err| anyhow::anyhow!("failed to duplicate exported DMA-BUF fd: {err}"))?;
    let fourcc = Fourcc::try_from(cloned.fourcc)
        .map_err(|err| anyhow::anyhow!("invalid DMA-BUF fourcc {:#x}: {err}", cloned.fourcc))?;
    let modifier = Modifier::from(cloned.modifier);
    let w = i32::try_from(cloned.width.max(1)).unwrap_or(1);
    let h = i32::try_from(cloned.height.max(1)).unwrap_or(1);
    let mut builder = Dmabuf::builder((w, h), fourcc, modifier, DmabufFlags::empty());
    builder.add_plane(cloned.fd, 0, cloned.offset, cloned.stride);
    let dmabuf = builder
        .build()
        .ok_or_else(|| anyhow::anyhow!("failed to construct Smithay Dmabuf"))?;
    renderer
        .import_dmabuf(&dmabuf, None)
        .map_err(|err| anyhow::anyhow!("GlesRenderer::import_dmabuf failed: {err}"))
}

/// Filtering options controlling which elements are included in a scene pass (normal display vs
/// offscreen screenshot/recording/screencopy capture).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneCaptureOptions {
    /// Whether the pointer cursor element should be rendered.
    pub include_cursor: bool,
    /// When `true`, skips capture UI surfaces (`capture-overlay`, `capture-hud`) so screenshots
    /// and recordings never capture their own chrome.
    pub exclude_capture_ui: bool,
    /// When `Some(id)`, isolates rendering to the specified window (and its popups) without bars
    /// or other overlapping windows.
    pub only_window: Option<WindowId>,
}

impl SceneCaptureOptions {
    /// Default options for live display rendering.
    #[must_use]
    pub const fn display() -> Self {
        Self {
            include_cursor: true,
            exclude_capture_ui: false,
            only_window: None,
        }
    }
}

fn push_shell_panel_elements_for_layer(
    elements: &mut Vec<KylverRenderElement<GlesRenderer>>,
    renderer: &mut GlesRenderer,
    state: &KylverState,
    scene: &SceneRenderState,
    layer: PanelLayer,
    exclude_capture_ui: bool,
) -> anyhow::Result<()> {
    for panel in state.shell.visible_panels_front_to_back() {
        if panel.layer != layer {
            continue;
        }
        if exclude_capture_ui
            && matches!(
                panel.panel_key.as_str(),
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
            )
        {
            continue;
        }
        let Some(backing) = scene.shell_panels.get(&panel.id) else {
            continue;
        };
        let pos = (f64::from(panel.geometry.x), f64::from(panel.geometry.y));
        let alpha = f32::from(panel.last_glass.opacity_u8) / 255.0;

        match backing {
            ShellPanelBacking::Dmabuf { buffer, .. } => {
                let elem = TextureRenderElement::from_texture_render_buffer(
                    pos,
                    buffer,
                    Some(alpha),
                    None,
                    None,
                    Kind::Unspecified,
                );
                elements.push(KylverRenderElement::Texture(elem));
            }
            ShellPanelBacking::Memory { buffer, .. } => {
                let elem = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    pos,
                    buffer,
                    Some(alpha),
                    None,
                    None,
                    Kind::Unspecified,
                )
                .map_err(|err| {
                    anyhow::anyhow!("failed to prepare shell panel render element: {err}")
                })?;
                elements.push(KylverRenderElement::Memory(elem));
            }
        }
    }
    Ok(())
}

/// Builds the complete scene element list in **front-to-back** order (required by Smithay's
/// `DrmCompositor`; nested `winit` drawing reverses this vector to draw back-to-front).
///
/// Client textures are sampled **1:1 native** (only honoring explicit `pose.scale` transforms,
/// never stretching to fit an in-flight resize rect), clipped cleanly to the animated rect via
/// [`CropRenderElement`], padded on exposed growing strips with `surface.canvas`, and briefly
/// crossfaded across newly committed resize frames.
///
/// # Errors
/// Returns an error if Smithay fails to upload a shell panel or cursor memory render buffer.
pub fn build_scene_elements(
    renderer: &mut GlesRenderer,
    state: &KylverState,
    scene: &mut SceneRenderState,
    cursor_buffer: Option<&MemoryRenderBuffer>,
) -> anyhow::Result<Vec<KylverRenderElement<GlesRenderer>>> {
    build_scene_elements_with_options(
        renderer,
        state,
        scene,
        cursor_buffer,
        SceneCaptureOptions::display(),
    )
}

/// Builds scene elements in front-to-back order with explicit capture filtering options.
///
/// # Errors
/// Returns an error if Smithay fails to upload a shell panel or cursor memory render buffer.
pub fn build_scene_elements_with_options(
    renderer: &mut GlesRenderer,
    state: &KylverState,
    scene: &mut SceneRenderState,
    cursor_buffer: Option<&MemoryRenderBuffer>,
    options: SceneCaptureOptions,
) -> anyhow::Result<Vec<KylverRenderElement<GlesRenderer>>> {
    let now = Instant::now();
    let mut elements = Vec::new();
    let isolating_window = options.only_window.is_some();

    // 1. Pointer cursor (topmost on bare-metal TTY outputs). Honors client cursor surfaces,
    // hidden cursors (e.g. fullscreen YouTube), and active FPS pointer locks while keeping our
    // software cursor visible over the Start Menu or exclusive shell overlay.
    if options.include_cursor
        && let Some(cursor) = cursor_buffer
    {
        let force_default_cursor = state.shell.has_visible_overlay_or_launcher();
        let locked_hidden = !force_default_cursor && state.is_pointer_locked();
        match &state.cursor_status {
            _ if locked_hidden => {}
            CursorImageStatus::Hidden if !force_default_cursor => {}
            CursorImageStatus::Surface(cursor_surface) if !force_default_cursor => {
                let hotspot = with_states(cursor_surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
                        .unwrap_or_default()
                });
                let cx = state.pointer_location.x.round() as i32 - hotspot.x;
                let cy = state.pointer_location.y.round() as i32 - hotspot.y;
                let cursor_elems = render_elements_from_surface_tree::<
                    _,
                    WaylandSurfaceRenderElement<GlesRenderer>,
                >(
                    renderer, cursor_surface, (cx, cy), 1.0, 1.0, Kind::Cursor
                );
                if cursor_elems.is_empty() {
                    let fallback = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        (state.pointer_location.x, state.pointer_location.y),
                        cursor,
                        None,
                        None,
                        None,
                        Kind::Cursor,
                    )
                    .map_err(|err| {
                        anyhow::anyhow!("failed to prepare fallback cursor render element: {err}")
                    })?;
                    elements.push(KylverRenderElement::Memory(fallback));
                } else {
                    for elem in cursor_elems {
                        elements.push(KylverRenderElement::Popup(elem));
                    }
                }
            }
            _ => {
                let cursor_elem = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    (state.pointer_location.x, state.pointer_location.y),
                    cursor,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                )
                .map_err(|err| anyhow::anyhow!("failed to prepare cursor render element: {err}"))?;
                elements.push(KylverRenderElement::Memory(cursor_elem));
            }
        }
    }

    // 1b. Client-supplied drag-and-drop preview icon (file thumbnail, Chrome tab, text snippet)
    // drawn right beneath the cursor sprite and above all windows, popups, and bars.
    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
    {
        let icon_x = state.pointer_location.x.round() as i32 + dnd_icon.offset.x;
        let icon_y = state.pointer_location.y.round() as i32 + dnd_icon.offset.y;
        let dnd_elems =
            render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                renderer,
                &dnd_icon.surface,
                (icon_x, icon_y),
                1.0,
                1.0,
                Kind::Unspecified,
            );
        for elem in dnd_elems {
            elements.push(KylverRenderElement::Popup(elem));
        }
    }

    // 2a. Out-of-process `kylver-shell` Overlay panels (e.g. Start Menu, modals, HUDs) above
    // everything including fullscreen windows.
    if !isolating_window {
        push_shell_panel_elements_for_layer(
            &mut elements,
            renderer,
            state,
            scene,
            PanelLayer::Overlay,
            options.exclude_capture_ui,
        )?;
    }

    let has_fullscreen = state.core.has_active_fullscreen();

    // 2c. Out-of-process `kylver-shell` Top layer panels (popovers, quick settings, notifications),
    // hidden while a fullscreen window covers the output to match pointer hit-testing.
    if !isolating_window && !has_fullscreen {
        push_shell_panel_elements_for_layer(
            &mut elements,
            renderer,
            state,
            scene,
            PanelLayer::Top,
            options.exclude_capture_ui,
        )?;
    }

    // Prepare front-to-back window ordering once (reused for both popups and windows).
    let focused_id = state.core.focused_window();
    let grabbed_id = state.core.grabbed_window();
    let drop_target_id = state.core.active_drop_target();
    let pad_color = pad_canvas_color();

    let live_ids: HashSet<WindowId> = state.windows.keys().copied().collect();
    scene.prune_closed(&live_ids);

    let mut ordered: Vec<(WindowId, kylver_core::WindowPose, Size, bool)> = state
        .core
        .windows_back_to_front()
        .into_iter()
        .filter(|win| options.only_window.is_none_or(|target| win.id == target))
        .map(|win| {
            let pose = state.visual_pose(win.id).unwrap_or(win.desired_pose);
            (win.id, pose, win.committed_size, win.fullscreen)
        })
        .collect();
    ordered.sort_by_key(|(id, pose, _, _)| (pose.z_index, *id));
    ordered.reverse();

    // 3a. XWayland override-redirect windows (Steam dropdown menus, tooltips, popups) rendered
    // front-to-back ABOVE all managed windows and the top bar, unclipped at their exact X11 coords.
    if !isolating_window {
        for or_win in state.override_redirect_windows.iter().rev() {
            if !or_win.alive() {
                continue;
            }
            let Some(wl_surface) = or_win.wl_surface() else {
                continue;
            };
            let geo = or_win.geometry();
            let or_elems =
                render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                    renderer,
                    &wl_surface,
                    (geo.loc.x, geo.loc.y),
                    1.0,
                    1.0,
                    Kind::Unspecified,
                );
            for elem in or_elems {
                elements.push(KylverRenderElement::Popup(elem));
            }
        }
    }

    // 3b. Active xdg_popup trees (Chromium context menus, tooltips, dropdowns, submenus) rendered
    // ABOVE all windows and the top bar, unclipped by parent window bounds.
    for &(win_id, pose, _, _) in &ordered {
        let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
            continue;
        };
        let win_x = pose.rect.x.round() as i32;
        let win_y = pose.rect.y.round() as i32;
        let popups: Vec<_> = PopupManager::popups_for_surface(toplevel.wl_surface()).collect();
        for (popup, popup_loc) in popups.into_iter().rev() {
            let popup_geo_loc = popup.geometry().loc;
            let px = win_x + popup_loc.x - popup_geo_loc.x;
            let py = win_y + popup_loc.y - popup_geo_loc.y;
            let popup_elems =
                render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                    renderer,
                    popup.wl_surface(),
                    (px, py),
                    1.0,
                    pose.opacity,
                    Kind::Unspecified,
                );
            for elem in popup_elems {
                elements.push(KylverRenderElement::Popup(elem));
            }
        }
    }

    // 4. Docked status bar (out-of-process `kylver-shell` Bar layer panels). Hidden while
    // fullscreen.
    if !isolating_window && !has_fullscreen {
        push_shell_panel_elements_for_layer(
            &mut elements,
            renderer,
            state,
            scene,
            PanelLayer::Bar,
            options.exclude_capture_ui,
        )?;
    }

    // 5. Managed windows in front-to-back order.
    for (win_id, pose, committed_size, is_fullscreen) in ordered {
        let vis_w_f = (pose.rect.width * pose.scale).max(1.0);
        let vis_h_f = (pose.rect.height * pose.scale).max(1.0);
        let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
        let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;

        let x = vis_x_f.round() as i32;
        let y = vis_y_f.round() as i32;
        let vis_w = (vis_w_f.round() as i32).max(1);
        let vis_h = (vis_h_f.round() as i32).max(1);
        let clip_rect = Rectangle::<i32, Physical>::new((x, y).into(), (vis_w, vis_h).into());

        // 5a. Outer non-overlapping 4-edge border strips (omitted for fullscreen windows).
        if !is_fullscreen {
            let (border_color, b) = if grabbed_id == Some(win_id) {
                (GRABBED_BORDER, ACTIVE_BORDER_WIDTH_PX)
            } else if drop_target_id == Some(win_id) {
                (DROP_TARGET_BORDER, ACTIVE_BORDER_WIDTH_PX)
            } else if focused_id == Some(win_id) {
                (FOCUSED_BORDER, BORDER_WIDTH_PX)
            } else {
                (UNFOCUSED_BORDER, BORDER_WIDTH_PX)
            };

            let edge_ids = scene
                .border_ids
                .entry(win_id)
                .or_insert_with(|| [Id::new(), Id::new(), Id::new(), Id::new()]);
            let outer_w = vis_w + b * 2;
            let border_rects = [
                Rectangle::<i32, Physical>::new((x - b, y - b).into(), (outer_w, b).into()),
                Rectangle::<i32, Physical>::new((x - b, y + vis_h).into(), (outer_w, b).into()),
                Rectangle::<i32, Physical>::new((x - b, y).into(), (b, vis_h).into()),
                Rectangle::<i32, Physical>::new((x + vis_w, y).into(), (b, vis_h).into()),
            ];
            for (edge_id, rect) in edge_ids.iter().zip(border_rects) {
                elements.push(KylverRenderElement::Solid(SolidColorRenderElement::new(
                    edge_id.clone(),
                    rect,
                    CommitCounter::default(),
                    border_color,
                    Kind::Unspecified,
                )));
            }
        }

        // 1:1 native pixel sampling: honor only explicit `pose.scale` (1.0 during resizes).
        let pose_scale = f64::from(pose.scale.clamp(0.05, 8.0));
        let surface_scale = Scale::from((pose_scale, pose_scale));

        // 5b. Render live client surface tree anchored by subtracting any Wayland CSD window
        // geometry offset so Chromium / GTK4 content sits flush inside `clip_rect`.
        let mut live_surfaces = Vec::new();
        let mut surf_x = x;
        let mut surf_y = y;
        if let Some(window) = state.windows.get(&win_id)
            && let Some(wl_surface) = window.wl_surface()
        {
            let geo_offset = match window {
                ManagedWindow::Wayland(_) => window_geometry_offset(&wl_surface),
                ManagedWindow::X11(_) => (0, 0).into(),
            };
            surf_x = x - geo_offset.x;
            surf_y = y - geo_offset.y;

            let raw_surfaces =
                render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                    renderer,
                    &wl_surface,
                    (surf_x, surf_y),
                    1.0,
                    pose.opacity,
                    Kind::Unspecified,
                );
            for elem in raw_surfaces {
                let scaled = RescaleRenderElement::from_element(
                    elem,
                    (surf_x, surf_y).into(),
                    surface_scale,
                );
                if let Some(cropped) = CropRenderElement::from_element(scaled, 1.0, clip_rect) {
                    live_surfaces.push(KylverRenderElement::Surface(cropped));
                }
            }

            // Capture zero-copy Arc<GlesTexture> snapshot only when the client committed a new
            // buffer or size (avoids per-frame TextureBuffer churn during pointer motion).
            let ctx_id = renderer.context_id();
            let current_commit = with_renderer_surface_state(&wl_surface, |rs| rs.current_commit());
            if let Some(commit) = current_commit
                && !scene.snapshot_matches_commit(win_id, commit, committed_size)
            {
                let current_tex = with_renderer_surface_state(&wl_surface, |rs| {
                    rs.texture::<GlesTexture>(ctx_id)
                        .map(|tex| (tex.clone(), rs.buffer_scale().max(1), rs.buffer_transform()))
                })
                .flatten();
                if let Some((tex, buf_scale, buf_transform)) = current_tex {
                    let tex_buf =
                        TextureBuffer::from_texture(renderer, tex, buf_scale, buf_transform, None);
                    scene.update_snapshot(win_id, commit, committed_size, tex_buf, now);
                }
            }
        }

        // 5c. Optional smooth ease-out crossfade of the previous 1:1 texture right over the new
        // resized frame, clipped to the same animated rect.
        if let Some((old_buf, old_alpha)) = scene.active_crossfade(win_id, now) {
            let fade_elem = TextureRenderElement::from_texture_buffer(
                (f64::from(surf_x), f64::from(surf_y)),
                old_buf,
                Some(old_alpha * pose.opacity),
                None,
                None,
                Kind::Unspecified,
            );
            let scaled = RescaleRenderElement::from_element(
                fade_elem,
                (surf_x, surf_y).into(),
                surface_scale,
            );
            if let Some(cropped) = CropRenderElement::from_element(scaled, 1.0, clip_rect) {
                elements.push(KylverRenderElement::Crossfade(cropped));
            }
        }

        // 5d. Live 1:1 cropped client surfaces.
        elements.extend(live_surfaces);

        // 5e. Exposed growing backdrop pad strips (`surface.base`) behind client surfaces.
        let pad_ids = scene
            .pad_ids
            .entry(win_id)
            .or_insert_with(|| [Id::new(), Id::new()]);
        let pad_strips = compute_pad_strips(clip_rect, committed_size, pose.scale);
        for (pad_id, maybe_rect) in pad_ids.iter().zip(pad_strips) {
            if let Some(rect) = maybe_rect {
                elements.push(KylverRenderElement::Solid(SolidColorRenderElement::new(
                    pad_id.clone(),
                    rect,
                    CommitCounter::default(),
                    pad_color,
                    Kind::Unspecified,
                )));
            }
        }
    }

    // 6. Out-of-process `kylver-shell` Bottom & Background layer panels behind managed windows.
    if !isolating_window {
        push_shell_panel_elements_for_layer(
            &mut elements,
            renderer,
            state,
            scene,
            PanelLayer::Bottom,
            options.exclude_capture_ui,
        )?;
        push_shell_panel_elements_for_layer(
            &mut elements,
            renderer,
            state,
            scene,
            PanelLayer::Background,
            options.exclude_capture_ui,
        )?;
    }

    Ok(elements)
}

/// Generates a crisp 16×22 RGBA8 pointer arrow sprite (`hotspot = (0, 0)`) for bare-metal TTY
/// compositing without external cursor theme dependencies.
#[must_use]
pub fn create_cursor_buffer() -> MemoryRenderBuffer {
    let rgba = default_cursor_rgba();
    let mut buffer = MemoryRenderBuffer::new(
        Fourcc::Abgr8888,
        (CURSOR_WIDTH, CURSOR_HEIGHT),
        1,
        Transform::Normal,
        None,
    );
    {
        let mut ctx = buffer.render();
        let _ = ctx.draw(
            |dst| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                let len = dst.len().min(rgba.len());
                dst[..len].copy_from_slice(&rgba[..len]);
                Ok(vec![Rectangle::from_size(
                    (CURSOR_WIDTH, CURSOR_HEIGHT).into(),
                )])
            },
        );
    }
    buffer
}

/// Returns the default 16×22 RGBA8 pointer arrow pixels (`hotspot = (0, 0)`), shared between the
/// bare-metal DRM software cursor and XWayland's default root cursor.
#[must_use]
pub fn default_cursor_rgba() -> Vec<u8> {
    const PATTERN: [&str; CURSOR_HEIGHT as usize] = [
        "X...............",
        "XX..............",
        "X.X.............",
        "X..X............",
        "X...X...........",
        "X....X..........",
        "X.....X.........",
        "X......X........",
        "X.......X.......",
        "X........X......",
        "X.........X.....",
        "X..........X....",
        "X......XXXXX....",
        "X...X..X........",
        "X..X.X..X.......",
        "X.X..X..X.......",
        "XX....X..X......",
        "X.....X..X......",
        ".......X..X.....",
        ".......X..X.....",
        "........XX......",
        "................",
    ];
    rasterize_cursor_rgba(&PATTERN)
}

/// Converts the ASCII outline pattern into RGBA8 bytes with dark outline and bright white interior.
#[must_use]
pub fn rasterize_cursor_rgba(pattern: &[&str]) -> Vec<u8> {
    let mut out = vec![0u8; (CURSOR_WIDTH * CURSOR_HEIGHT * 4) as usize];
    for (y, row) in pattern.iter().enumerate() {
        let bytes = row.as_bytes();
        let first_x = bytes.iter().position(|&b| b == b'X');
        let last_x = bytes.iter().rposition(|&b| b == b'X');
        for (x, &ch) in bytes.iter().enumerate() {
            let idx = (y * (CURSOR_WIDTH as usize) + x) * 4;
            if ch == b'X' {
                out[idx] = 11;
                out[idx + 1] = 14;
                out[idx + 2] = 20;
                out[idx + 3] = 255;
            } else if let (Some(lo), Some(hi)) = (first_x, last_x)
                && x > lo
                && x < hi
                && y < 20
            {
                let left_walls = bytes[..x].iter().filter(|&&b| b == b'X').count();
                let is_gap = (13..=17).contains(&y) && left_walls == 2;
                let is_single_stem_row = y == 17 && left_walls == 1;
                if !is_gap && !is_single_stem_row {
                    out[idx] = 244;
                    out[idx + 1] = 247;
                    out[idx + 2] = 252;
                    out[idx + 3] = 255;
                }
            }
        }
    }
    out
}
