//! Shared 1:1 native-pixel scene construction, clip/pad geometry, zero-copy resize crossfade,
//! out-of-process `kylver-shell` panel synchronization (`MemfdPanelHost`), and software cursor
//! sprite generation used by both the nested (`winit`) and bare-metal TTY (`drm`) backends.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use kylver_core::{GradientKind, OVERVIEW_FILTER_HUD_INSET, Size, TabStripSpec, WindowId};
use kylver_gpu::{
    DecorationDrawOutput, DecorationRenderHost, DecorationSurfaceId, ExportedDmabuf, GpuError,
    GradientRingDraw, MemfdPanelHost, PanelId, PanelRenderOutput, VulkanHostContext,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;
use kylver_ssd::{
    CompiledOverviewHud, CompiledPass, CompiledTabIndicator, CompiledWindowLabel,
    DEFAULT_LABEL_HEIGHT, DecorationPass, OverviewEmptyStateSpec, OverviewFilterBarSpec,
    RenderMode, SsdEngine, WindowLabelSpec,
};
use kylver_tokens::SemanticTokens;
use smithay::{
    backend::{
        allocator::{
            Fourcc, Modifier,
            dmabuf::{Dmabuf, DmabufFlags},
        },
        renderer::{
            Color32F, ImportDma, ImportMem, Renderer, Texture,
            element::{
                Id, Kind, RenderElement, UnderlyingStorage,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorRenderElement,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
                texture::{TextureBuffer, TextureRenderBuffer, TextureRenderElement},
                utils::{CropRenderElement, RescaleRenderElement},
            },
            gles::{GlesRenderer, GlesTexProgram, GlesTexture},
            utils::{Buffer as SmithayBuffer, CommitCounter, with_renderer_surface_state},
        },
    },
    desktop::PopupManager,
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    render_elements,
    utils::{Buffer as BufferCoord, IsAlive, Logical, Physical, Rectangle, Scale, Transform},
    wayland::compositor::{TraversalAction, with_states, with_surface_tree_downward},
};
use tracing::warn;

use crate::{
    backend::rounded::{
        RoundedTextureElement, build_rounded_surface_tree, compile_rounded_corner_shader,
    },
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    rune_surface::{MAX_RUNE_SURFACE_DIMENSION, RUNE_SURFACE_PANEL_ID_BIT},
    state::{KylverState, managed_window_metadata, window_geometry_offset},
    wallpaper::WallpaperRenderer,
    xwayland::ManagedWindow,
};

/// Compositor background clear color fallback (dark slate matching `kylver-tokens`).
pub const BG_COLOR: Color32F = Color32F::new(0.06, 0.07, 0.10, 1.0);

/// Returns the active theme's `surface.base` color as an opaque [`Color32F`] clear color.
#[must_use]
pub fn theme_clear_color(state: &KylverState) -> Color32F {
    let base = state.theme_store.snapshot().tokens.surface.base;
    Color32F::new(base.r, base.g, base.b, 1.0)
}

const FOCUSED_BORDER: Color32F = Color32F::new(0.45, 0.67, 1.0, 1.0);
const UNFOCUSED_BORDER: Color32F = Color32F::new(0.22, 0.26, 0.34, 1.0);
const GRABBED_BORDER: Color32F = Color32F::new(0.98, 0.78, 0.36, 1.0);
const DROP_TARGET_BORDER: Color32F = Color32F::new(0.38, 0.88, 0.62, 1.0);
const BORDER_WIDTH_PX: i32 = 2;
const ACTIVE_BORDER_WIDTH_PX: i32 = 3;
const OVERVIEW_SCRIM_COLOR: Color32F = Color32F::new(0.03, 0.04, 0.06, 0.38);
const OVERVIEW_LABEL_GAP: i32 = 12;
const OVERVIEW_FILTER_BAR_TOP_MARGIN: i32 = 16;
const DROP_PREVIEW_ALPHA: f32 = 0.22;

/// Duration of the Niri-style ease-out crossfade when a client commits a newly resized frame.
const RESIZE_CROSSFADE_DURATION: Duration = Duration::from_millis(120);

/// Software pointer cursor sprite width in pixels.
pub const CURSOR_WIDTH: i32 = 16;
/// Software pointer cursor sprite height in pixels.
pub const CURSOR_HEIGHT: i32 = 22;

render_elements! {
    /// Unified front-to-back render element enum consumed by `DrmCompositor` and nested drawing.
    pub KylverRenderElement<=GlesRenderer>;
    /// Software cursor overlay or RGBA8 panel/decoration buffer (out-of-process / Offscreen fallback).
    Memory = MemoryRenderBufferRenderElement<GlesRenderer>,
    /// Zero-copy imported DMA-BUF texture from `MemfdPanelHost` or `DecorationRenderHost`.
    Texture = TextureRenderElement<GlesTexture>,
    /// Crisp fallback border strips, backdrop scrim, and exposed grow-pad strips.
    Solid = SolidColorRenderElement,
    /// Unclipped Wayland popups, X11 override-redirect menus/tooltips, and client cursors.
    Popup = WaylandSurfaceRenderElement<GlesRenderer>,
    /// Fading previous 1:1 client texture shown briefly across resize reflow transitions, or
    /// non-rounded DMA-BUF `kylver_rune_surface_v1` window textures.
    Crossfade = CropRenderElement<RescaleRenderElement<TextureRenderElement<GlesTexture>>>,
    /// Non-rounded `Offscreen` RGBA8 fallback `kylver_rune_surface_v1` window textures.
    RuneMemory = CropRenderElement<RescaleRenderElement<MemoryRenderBufferRenderElement<GlesRenderer>>>,
    /// Live 1:1 Wayland client surface clipped cleanly to the animated window rect.
    Surface = CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>,
    /// Live 1:1 Wayland client surface (or `kylver_rune_surface_v1` texture) clipped with
    /// anti-aliased rounded corners via GLES2 shader.
    Rounded = RoundedTextureElement,
}

impl KylverRenderElement {
    /// Returns a cloned handle to the underlying client Wayland [`SmithayBuffer`] when this
    /// element samples a Wayland surface (including rounded-corner surfaces and popups).
    ///
    /// Retaining these handles until the GPU composite pass signals prevents premature
    /// `wl_buffer.release` and `linux-drm-syncobj-v1` release-point signaling while the GPU is
    /// still reading client DMA-BUFs.
    pub fn client_buffer(&self, renderer: &mut GlesRenderer) -> Option<SmithayBuffer> {
        match self {
            Self::Rounded(elem) => elem.wayland_buffer().cloned(),
            other => match other.underlying_storage(renderer) {
                Some(UnderlyingStorage::Wayland(buf)) => Some(buf.clone()),
                _ => None,
            },
        }
    }
}

/// Collects cloned Wayland client [`SmithayBuffer`] handles from all Wayland-backed scene elements
/// so the active backend can keep them alive until the GPU finishes reading them.
#[must_use]
pub fn collect_client_buffers(
    renderer: &mut GlesRenderer,
    elements: &[KylverRenderElement],
) -> Vec<SmithayBuffer> {
    elements
        .iter()
        .filter_map(|elem| elem.client_buffer(renderer))
        .collect()
}

fn surface_has_subsurfaces(surface: &WlSurface) -> bool {
    let root_id = surface.id();
    let has_child = std::cell::Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |surf, _, &()| {
            if surf.id() != root_id {
                has_child.set(true);
                TraversalAction::Break
            } else {
                TraversalAction::DoChildren(())
            }
        },
        |_, _, &()| {},
        |_, _, &()| !has_child.get(),
    );
    has_child.get()
}

enum ShellPanelBacking {
    Dmabuf {
        buffer: TextureRenderBuffer<GlesTexture>,
        texture: GlesTexture,
        target_generation: u64,
        commit: CommitCounter,
    },
    Memory {
        buffer: MemoryRenderBuffer,
        texture: Option<GlesTexture>,
        width: u32,
        height: u32,
        commit: CommitCounter,
    },
}

struct WindowSnapshot {
    commit: CommitCounter,
    committed_size: Size,
    buffer: TextureBuffer<GlesTexture>,
    wayland_buffer: SmithayBuffer,
}

struct ResizeCrossfade {
    old_buffer: TextureBuffer<GlesTexture>,
    _wayland_buffer: SmithayBuffer,
    started_at: Instant,
    duration: Duration,
}

#[derive(Clone, Copy)]
struct WindowDecorationPlan {
    client_radii: [f32; 4],
    continuous_corners: bool,
    underlay: Option<(DecorationSurfaceId, RenderMode)>,
    overlay: Option<(DecorationSurfaceId, RenderMode)>,
    label: Option<(DecorationSurfaceId, u32, u32)>,
    tab_indicator: Option<(DecorationSurfaceId, i32, i32, u32, u32)>,
}

/// O(1) cache key capturing every input that can affect compiled window decorations, overview
/// label pills, tab strip indicators, or overview HUD pills during [`sync_window_decorations`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DecorationSyncKey {
    ctx_gen: u64,
    ssd_revision: u64,
    geometry_revision: u64,
    metadata_revision: u64,
    theme_rev: u64,
    animations_enabled: bool,
    out_w: u32,
    live_window_count: usize,
    overview_active: bool,
    overview_selected: Option<WindowId>,
    overview_hovered: Option<WindowId>,
    overview_workspace: u32,
    overview_filter_hash: u64,
    overview_matched_count: usize,
    overview_total_count: usize,
}

fn fnv1a_hash_str(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in s.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Persistent per-window render bookkeeping shared across frames by both `nested` and `drm`
/// backends: stable element IDs for borders/pad strips, zero-copy resize crossfade snapshots,
/// cached DMA-BUF / RGBA8 backings for out-of-process `kylver-shell` panels and Rune window
/// decorations, and the lazily compiled GLES2 rounded-corner client shader.
pub struct SceneRenderState {
    border_ids: HashMap<WindowId, [Id; 4]>,
    pad_ids: HashMap<WindowId, [Id; 2]>,
    overview_scrim_id: Id,
    drop_preview_id: Id,
    snapshots: HashMap<WindowId, WindowSnapshot>,
    crossfades: HashMap<WindowId, ResizeCrossfade>,
    shell_panels: HashMap<PanelId, ShellPanelBacking>,
    decoration_backings: HashMap<DecorationSurfaceId, ShellPanelBacking>,
    window_decorations: HashMap<WindowId, WindowDecorationPlan>,
    overview_filter_bar: Option<(DecorationSurfaceId, u32, u32)>,
    overview_empty_state: Option<(DecorationSurfaceId, u32, u32)>,
    deco_ctx_generation: u64,
    last_deco_sync_key: Option<DecorationSyncKey>,
    #[cfg(test)]
    pub(crate) deco_sync_full_runs: u64,
    rounded_program: Option<GlesTexProgram>,
    rounded_program_attempted: bool,
    solid_white_texture: Option<GlesTexture>,
    solid_white_attempted: bool,
    wallpaper: WallpaperRenderer,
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
            overview_scrim_id: Id::new(),
            drop_preview_id: Id::new(),
            snapshots: HashMap::new(),
            crossfades: HashMap::new(),
            shell_panels: HashMap::new(),
            decoration_backings: HashMap::new(),
            window_decorations: HashMap::new(),
            overview_filter_bar: None,
            overview_empty_state: None,
            deco_ctx_generation: 0,
            last_deco_sync_key: None,
            #[cfg(test)]
            deco_sync_full_runs: 0,
            rounded_program: None,
            rounded_program_attempted: false,
            solid_white_texture: None,
            solid_white_attempted: false,
            wallpaper: WallpaperRenderer::new(),
        }
    }

    /// Lazily compiles and returns the GLES2 rounded-corner client clipping program.
    fn rounded_corner_program(&mut self, renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
        if !self.rounded_program_attempted {
            self.rounded_program_attempted = true;
            match compile_rounded_corner_shader(renderer) {
                Ok(prog) => self.rounded_program = Some(prog),
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed to compile GLES2 rounded-corner client shader; falling back to rectangular client clipping"
                    );
                }
            }
        }
        self.rounded_program.clone()
    }

    /// Lazily uploads a 1x1 opaque white RGBA8 texture used to render `wp_single_pixel_buffer_v1`
    /// subsurfaces through the rounded-corner shader without dropping back to square corners.
    fn solid_white_texture(&mut self, renderer: &mut GlesRenderer) -> Option<GlesTexture> {
        if !self.solid_white_attempted {
            self.solid_white_attempted = true;
            match renderer.import_memory(
                &[255, 255, 255, 255],
                Fourcc::Abgr8888,
                (1, 1).into(),
                false,
            ) {
                Ok(tex) => self.solid_white_texture = Some(tex),
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed to upload 1x1 white texture for rounded single-pixel subsurfaces"
                    );
                }
            }
        }
        self.solid_white_texture.clone()
    }

    /// Clears all cached Rune window decoration backings (e.g. after `GPU_LOST` recovery).
    pub fn clear_decorations(&mut self) {
        self.decoration_backings.clear();
        self.window_decorations.clear();
        self.overview_filter_bar = None;
        self.overview_empty_state = None;
        self.last_deco_sync_key = None;
    }

    #[cfg(test)]
    pub(crate) fn window_decoration_surface_ids(
        &self,
        window_id: WindowId,
    ) -> (Option<DecorationSurfaceId>, Option<DecorationSurfaceId>) {
        self.window_decorations
            .get(&window_id)
            .map_or((None, None), |plan| {
                (
                    plan.underlay.map(|(id, _)| id),
                    plan.overlay.map(|(id, _)| id),
                )
            })
    }

    #[cfg(test)]
    pub(crate) fn has_decoration_backing(&self, id: DecorationSurfaceId) -> bool {
        self.decoration_backings.contains_key(&id)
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
        if let Some(ShellPanelBacking::Dmabuf { buffer, commit, .. }) =
            self.shell_panels.get_mut(&id)
        {
            commit.increment();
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
            texture: stored_tex,
            target_generation: cur_gen,
            commit,
        }) = self.shell_panels.get_mut(&id)
        {
            *stored_tex = texture.clone();
            buffer.update_from_texture(renderer, texture, 1, Transform::Normal, None);
            *cur_gen = target_generation;
            commit.increment();
            let mut ctx = buffer.render();
            let _ = ctx.draw(
                |tex| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                    Ok(vec![Rectangle::from_size(tex.size())])
                },
            );
        } else {
            let stored_tex = texture.clone();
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
            let mut commit = CommitCounter::default();
            commit.increment();
            self.shell_panels.insert(
                id,
                ShellPanelBacking::Dmabuf {
                    buffer,
                    texture: stored_tex,
                    target_generation,
                    commit,
                },
            );
        }
    }

    fn set_shell_panel_pixels(
        &mut self,
        id: PanelId,
        width: u32,
        height: u32,
        rgba: &[u8],
        renderer: Option<&mut GlesRenderer>,
    ) {
        let clamped_w = width.max(1);
        let clamped_h = height.max(1);
        let w = i32::try_from(clamped_w).unwrap_or(1);
        let h = i32::try_from(clamped_h).unwrap_or(1);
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
                    texture: None,
                    width: clamped_w,
                    height: clamped_h,
                    commit: CommitCounter::default(),
                },
            );
        }
        let uploaded_tex = if (id.0 & RUNE_SURFACE_PANEL_ID_BIT) != 0
            && let Some(renderer) = renderer
            && let Some(expected_len) = (clamped_w as usize)
                .checked_mul(clamped_h as usize)
                .and_then(|px| px.checked_mul(4))
            && rgba.len() >= expected_len
        {
            renderer
                .import_memory(
                    &rgba[..expected_len],
                    Fourcc::Abgr8888,
                    (w, h).into(),
                    false,
                )
                .ok()
        } else {
            None
        };
        if let Some(ShellPanelBacking::Memory {
            buffer,
            texture,
            width: cur_w,
            height: cur_h,
            commit,
        }) = self.shell_panels.get_mut(&id)
        {
            *texture = uploaded_tex;
            commit.increment();
            let mut ctx = buffer.render();
            if *cur_w != clamped_w || *cur_h != clamped_h {
                ctx.resize((w, h));
                *cur_w = clamped_w;
                *cur_h = clamped_h;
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

    /// Synchronizes the compositor-native wallpaper renderer against the active theme snapshot
    /// and current output size. Returns `true` when a newly decoded wallpaper or crossfade step
    /// requires a redraw.
    pub fn sync_wallpaper(&mut self, state: &KylverState) -> bool {
        let snap = state.theme_store.snapshot();
        let out = state.core.output_size();
        let base = snap.tokens.surface.base;
        let to_u8 = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.wallpaper.sync(
            snap.tokens.wallpaper.as_deref(),
            snap.tokens.wallpaper_fit,
            out.width.max(1) as u32,
            out.height.max(1) as u32,
            [to_u8(base.r), to_u8(base.g), to_u8(base.b), 255],
        )
    }

    /// Returns `true` while any window has an in-flight resize texture crossfade or a wallpaper
    /// decode/crossfade transition is active.
    #[must_use]
    pub fn has_active_crossfades(&self) -> bool {
        !self.crossfades.is_empty() || self.wallpaper.is_animating()
    }

    fn prune_closed(&mut self, live: &HashSet<WindowId>) {
        self.border_ids.retain(|id, _| live.contains(id));
        self.pad_ids.retain(|id, _| live.contains(id));
        self.snapshots.retain(|id, _| live.contains(id));
        self.crossfades.retain(|id, _| live.contains(id));
        self.window_decorations.retain(|id, _| live.contains(id));
        self.decoration_backings.retain(|surf_id, _| match surf_id {
            DecorationSurfaceId::NineSlicePatch(_)
            | DecorationSurfaceId::OverviewFilterBar
            | DecorationSurfaceId::OverviewEmptyState => true,
            DecorationSurfaceId::WindowNineSlice { window_id, .. }
            | DecorationSurfaceId::WindowFullFrame { window_id, .. }
            | DecorationSurfaceId::WindowLabel { window_id }
            | DecorationSurfaceId::TabIndicator { window_id } => live.contains(window_id),
        });
    }

    fn snapshot_matches_commit(&self, win_id: WindowId, commit: CommitCounter, size: Size) -> bool {
        self.snapshots
            .get(&win_id)
            .is_some_and(|s| s.commit == commit && s.committed_size == size)
    }

    fn clear_snapshot(&mut self, win_id: WindowId) {
        self.snapshots.remove(&win_id);
        self.crossfades.remove(&win_id);
    }

    fn update_snapshot(
        &mut self,
        win_id: WindowId,
        commit: CommitCounter,
        committed_size: Size,
        buffer: TextureBuffer<GlesTexture>,
        wayland_buffer: SmithayBuffer,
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
                    _wayland_buffer: prev.wayland_buffer.clone(),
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
                wayland_buffer,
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

/// Synchronizes pending out-of-process `kylver-shell` panel and `kylver_rune_surface_v1`
/// registrations, ring attachments, resizes, and `commit_frame`s into [`MemfdPanelHost`], caches
/// imported DMA-BUF textures in `GlesRenderer` across frames (re-importing only when
/// `target_generation` changes on allocation, resize, or GPU reset), and queues `frame_done`
/// acknowledgements for the backend to flush at frame presentation (VBlank on DRM / submit on
/// nested).
///
/// Hidden shell panels (and un-sized Rune surfaces) with no pending commit are deferred lazily so
/// unused surfaces do not allocate Vulkan render targets or Rune renderers until needed.
///
/// Returns `true` if any panel or Rune surface texture was updated or removed.
pub fn sync_memfd_panels(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    scene: &mut SceneRenderState,
    renderer: &mut GlesRenderer,
) -> bool {
    sync_memfd_panels_with_renderer(state, panel_host, scene, Some(renderer))
}

fn sync_memfd_panels_with_renderer(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    scene: &mut SceneRenderState,
    mut renderer: Option<&mut GlesRenderer>,
) -> bool {
    let mut updated = false;

    let _ = state.rune_surfaces.prune_dead_surfaces();

    for removed_id in state
        .shell
        .take_removed_panel_ids()
        .into_iter()
        .chain(state.rune_surfaces.take_removed_panel_ids())
    {
        let _ = panel_host.unregister_panel(removed_id);
        scene.remove_shell_panel(removed_id);
        updated = true;
    }

    if panel_host.gpu_lost() {
        match panel_host.handle_gpu_reset() {
            Ok(()) => {
                scene.clear_shell_panels();
                state.shell.send_gpu_reset();
                state.rune_surfaces.send_gpu_reset();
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
    let mut deferred_shell_frame_dones: Vec<(PanelId, u32, u32)> = Vec::new();
    let mut deferred_rune_frame_dones: Vec<(PanelId, u32, u32)> = Vec::new();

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
                                    } else if let Some(renderer) = renderer.as_deref_mut() {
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
                                    scene.set_shell_panel_pixels(
                                        panel.id,
                                        *pw,
                                        *ph,
                                        rgba,
                                        renderer.as_deref_mut(),
                                    );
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
                        deferred_shell_frame_dones.push((
                            panel.id,
                            commit.slot_idx,
                            commit.frame_seq,
                        ));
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

    if dmabuf_fallback_retry.is_none() {
        for record in state.rune_surfaces.surfaces_mut() {
            if record.pending_commit.is_none()
                && (record.logical_width == 0 || record.logical_height == 0)
                && panel_host.panel(record.id).is_none()
            {
                continue;
            }

            let width = record.logical_width.clamp(1, MAX_RUNE_SURFACE_DIMENSION);
            let height = record.logical_height.clamp(1, MAX_RUNE_SURFACE_DIMENSION);

            if panel_host.panel(record.id).is_none() {
                if let Err(err) =
                    panel_host.register_panel(record.id, &record.panel_key, width, height)
                {
                    if matches!(err, GpuError::DeviceLost) {
                        trigger_gpu_reset = true;
                    }
                    warn!(
                        panel = %record.id,
                        key = %record.panel_key,
                        error = %err,
                        "failed to register kylver_rune_surface_v1 on MemfdPanelHost"
                    );
                    if let Some(commit) = record.pending_commit.take()
                        && record.resource.is_alive()
                    {
                        record
                            .resource
                            .frame_done(commit.slot_idx, commit.frame_seq);
                    }
                    continue;
                }
            } else if panel_host
                .panel(record.id)
                .is_some_and(|existing| existing.width() != width || existing.height() != height)
                && let Err(err) = panel_host.resize(record.id, width, height)
            {
                if matches!(err, GpuError::DeviceLost) {
                    trigger_gpu_reset = true;
                }
                warn!(
                    panel = %record.id,
                    width,
                    height,
                    error = %err,
                    "failed to resize kylver_rune_surface_v1"
                );
            }

            if let Some(ring) = record.pending_ring.take()
                && let Err(err) = panel_host.attach_ring(record.id, ring)
            {
                warn!(
                    panel = %record.id,
                    error = %err,
                    "failed to attach memfd ring for kylver_rune_surface_v1 on MemfdPanelHost"
                );
            }

            if let Some(commit) = record.pending_commit.take() {
                match panel_host.ingest_commit(record.id, &commit) {
                    Ok(rendered) => {
                        let mut dmabuf_import_failed = false;
                        if let Some(surface) = panel_host.panel(record.id) {
                            let target_gen = surface.target_generation();
                            if (rendered || !scene.has_shell_panel_backing(record.id))
                                && let Some(output) = surface.output()
                            {
                                match output {
                                    PanelRenderOutput::Dmabuf(exported) => {
                                        if scene.has_shell_panel_dmabuf_generation(
                                            record.id, target_gen,
                                        ) {
                                            if scene.mark_shell_panel_dmabuf_damaged(record.id) {
                                                updated = true;
                                            }
                                        } else if let Some(renderer) = renderer.as_deref_mut() {
                                            match import_exported_dmabuf_texture(renderer, exported)
                                            {
                                                Ok(tex) => {
                                                    scene.update_shell_panel_dmabuf(
                                                        record.id, target_gen, renderer, tex,
                                                    );
                                                    updated = true;
                                                }
                                                Err(err) => {
                                                    warn!(
                                                        panel = %record.id,
                                                        error = %err,
                                                        "failed to import kylver_rune_surface_v1 DMA-BUF into GlesRenderer; falling back to Offscreen RGBA8"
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
                                        scene.set_shell_panel_pixels(
                                            record.id,
                                            *pw,
                                            *ph,
                                            rgba,
                                            renderer.as_deref_mut(),
                                        );
                                        updated = true;
                                    }
                                }
                            }
                        }
                        if dmabuf_import_failed && panel_host.prefers_dmabuf() {
                            dmabuf_fallback_retry = Some((record.id, commit));
                            break;
                        }
                        record.last_frame_seq = Some(commit.frame_seq);
                        deferred_rune_frame_dones.push((
                            record.id,
                            commit.slot_idx,
                            commit.frame_seq,
                        ));
                    }
                    Err(GpuError::DeviceLost) => {
                        trigger_gpu_reset = true;
                        if record.resource.is_alive() {
                            record
                                .resource
                                .frame_done(commit.slot_idx, commit.frame_seq);
                        }
                    }
                    Err(err) => {
                        warn!(
                            panel = %record.id,
                            frame_seq = commit.frame_seq,
                            error = %err,
                            "failed to ingest kylver_rune_surface_v1 commit"
                        );
                        if record.resource.is_alive() {
                            record
                                .resource
                                .frame_done(commit.slot_idx, commit.frame_seq);
                        }
                    }
                }
            }
        }
    }

    for (panel_id, slot_idx, frame_seq) in deferred_shell_frame_dones {
        state.shell.queue_frame_done(panel_id, slot_idx, frame_seq);
    }
    for (panel_id, slot_idx, frame_seq) in deferred_rune_frame_dones {
        state
            .rune_surfaces
            .queue_frame_done(panel_id, slot_idx, frame_seq);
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
                scene.set_shell_panel_pixels(retry_id, *pw, *ph, rgba, renderer);
                updated = true;
            }
            state.shell.send_gpu_reset();
            state.rune_surfaces.send_gpu_reset();
        }
        if let Some(panel) = state.shell.panel_mut(retry_id) {
            panel.last_frame_seq = Some(retry_commit.frame_seq);
            if panel.resource.is_alive() {
                panel
                    .resource
                    .frame_done(retry_commit.slot_idx, retry_commit.frame_seq);
            }
        } else if let Some(record) = state.rune_surfaces.by_panel_id_mut(retry_id) {
            record.last_frame_seq = Some(retry_commit.frame_seq);
            if record.resource.is_alive() {
                record
                    .resource
                    .frame_done(retry_commit.slot_idx, retry_commit.frame_seq);
            }
        }
        // Acknowledge any remaining queued commits on other panels/surfaces after switching hosts.
        state.ack_headless_shell_frames();
    } else if trigger_gpu_reset {
        match panel_host.handle_gpu_reset() {
            Ok(()) => {
                scene.clear_shell_panels();
                state.shell.send_gpu_reset();
                state.rune_surfaces.send_gpu_reset();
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
    offscreen_host.advance_context_generation_past(panel_host.context_generation());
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

    for record in state.rune_surfaces.surfaces_mut() {
        if record.pending_commit.is_none()
            && (record.logical_width == 0 || record.logical_height == 0)
            && panel_host.panel(record.id).is_none()
        {
            continue;
        }
        let width = record.logical_width.max(1);
        let height = record.logical_height.max(1);
        if let Err(err) = offscreen_host.register_panel(record.id, &record.panel_key, width, height)
        {
            warn!(
                panel = %record.id,
                error = %err,
                "failed to re-register kylver_rune_surface_v1 on Offscreen MemfdPanelHost"
            );
            continue;
        }
        let ring = record
            .pending_ring
            .take()
            .or_else(|| record.reopen_ring_reader());
        if let Some(ring) = ring
            && let Err(err) = offscreen_host.attach_ring(record.id, ring)
        {
            warn!(
                panel = %record.id,
                error = %err,
                "failed to re-attach memfd ring for kylver_rune_surface_v1 on Offscreen MemfdPanelHost"
            );
        }
    }

    *panel_host = offscreen_host;
    scene.clear_shell_panels();
    true
}

/// Synchronizes compiled Rune SSD decorations, overview window label pills, and Niri-style tab
/// strip indicators for every visible window onto `decoration_host` (sharing `panel_host`'s single
/// [`VulkanHostContext`]) and imports/updates cached DMA-BUF or RGBA8 backings inside `scene`.
///
/// Returns `true` if any decoration texture was newly rendered or replaced.
pub fn sync_window_decorations(
    state: &mut KylverState,
    panel_host: &MemfdPanelHost,
    decoration_host: &mut DecorationRenderHost,
    scene: &mut SceneRenderState,
    renderer: &mut GlesRenderer,
) -> bool {
    sync_window_decorations_with_renderer(state, panel_host, decoration_host, scene, Some(renderer))
}

fn sync_window_decorations_with_renderer(
    state: &mut KylverState,
    panel_host: &MemfdPanelHost,
    decoration_host: &mut DecorationRenderHost,
    scene: &mut SceneRenderState,
    mut renderer: Option<&mut GlesRenderer>,
) -> bool {
    let ctx = panel_host.context();
    if ctx.gpu_lost() {
        return false;
    }

    let ctx_gen = panel_host.context_generation();
    if scene.deco_ctx_generation != 0 && scene.deco_ctx_generation != ctx_gen {
        if let Err(err) = decoration_host.handle_gpu_reset(ctx) {
            warn!(error = %err, "failed to rebuild DecorationRenderHost after GPU reset");
            return false;
        }
        scene.clear_decorations();
    }
    scene.deco_ctx_generation = ctx_gen;

    let snap = state.theme_store.snapshot();
    let theme_rev = snap.revision ^ state.decoration_registry.revision().rotate_left(32);
    let animations_enabled = snap.tokens.motion.animations_enabled;
    let overview_active = state.core.is_overview_active();
    let overview = state.core.overview();
    let overview_selected = overview.selected;
    let overview_hovered = overview.hovered;
    let overview_workspace = overview.workspace;
    let overview_matched_count = overview.items.len();
    let overview_total_count = overview.all_items.len();
    let out_w = state.core.output_size().width.max(1) as u32;

    let mut sync_key = DecorationSyncKey {
        ctx_gen,
        ssd_revision: state.ssd_engine.revision(),
        geometry_revision: state.reconciler.geometry_revision(),
        metadata_revision: state.metadata_revision(),
        theme_rev,
        animations_enabled,
        out_w,
        live_window_count: state.windows.len(),
        overview_active,
        overview_selected,
        overview_hovered,
        overview_workspace,
        overview_filter_hash: fnv1a_hash_str(&overview.filter_query),
        overview_matched_count,
        overview_total_count,
    };

    if !state.decorations_dirty && scene.last_deco_sync_key == Some(sync_key) {
        return false;
    }

    #[cfg(test)]
    {
        scene.deco_sync_full_runs += 1;
    }

    let overview_filter_query = overview.filter_query.clone();
    let started_dmabuf = decoration_host.prefers_dmabuf();

    decoration_host.begin_frame();
    let live_ids: HashSet<WindowId> = state.windows.keys().copied().collect();
    for removed in decoration_host.prune_windows(&live_ids) {
        scene.decoration_backings.remove(&removed);
    }

    struct SyncWindowEntry {
        id: WindowId,
        vis_w: u32,
        vis_h: u32,
        in_overview: bool,
        outgoing: bool,
        title: String,
        app_id: String,
        badge: Option<String>,
        tab_strip: Option<TabStripSpec>,
    }

    let entries: Vec<SyncWindowEntry> = state
        .reconciler
        .visible_windows(&state.core)
        .into_iter()
        .filter_map(|entry| {
            if entry.pose.hidden || entry.pose.opacity <= 0.01 {
                return None;
            }
            let win = state.core.window(entry.id)?;
            let vis_w = (entry.pose.rect.width * entry.pose.scale).round().max(1.0) as u32;
            let vis_h = (entry.pose.rect.height * entry.pose.scale).round().max(1.0) as u32;
            let (app_id, title) = if entry.in_overview {
                state
                    .windows
                    .get(&entry.id)
                    .map(managed_window_metadata)
                    .unwrap_or_else(|| (win.app_id.clone(), win.title.clone()))
            } else {
                (String::new(), String::new())
            };
            let badge = if entry.in_overview {
                state.overview_badge_for_window(entry.id)
            } else {
                None
            };
            let tab_strip = if entry.in_overview {
                None
            } else {
                entry.pose.tab_strip.clone()
            };
            Some(SyncWindowEntry {
                id: entry.id,
                vis_w,
                vis_h,
                in_overview: entry.in_overview,
                outgoing: entry.outgoing,
                title,
                app_id,
                badge,
                tab_strip,
            })
        })
        .collect();

    let mut updated = false;
    let mut next_plans = HashMap::new();

    for entry in entries {
        let is_transitioning = state
            .ssd_engine
            .is_window_transitioning(entry.id, animations_enabled);
        let compiled =
            state
                .ssd_engine
                .compile_window(entry.id, entry.vis_w, entry.vis_h, animations_enabled);

        let underlay = compiled.underlay.as_ref().and_then(|pass| {
            sync_single_decoration_pass(
                ctx,
                decoration_host,
                scene,
                renderer.as_deref_mut(),
                entry.id,
                pass,
                is_transitioning,
                &mut updated,
            )
            .map(|id| (id, pass.mode))
        });

        let overlay = compiled.overlay.as_ref().and_then(|pass| {
            sync_single_decoration_pass(
                ctx,
                decoration_host,
                scene,
                renderer.as_deref_mut(),
                entry.id,
                pass,
                is_transitioning,
                &mut updated,
            )
            .map(|id| (id, pass.mode))
        });

        let label = if entry.in_overview {
            let spec = WindowLabelSpec {
                window_id: entry.id,
                title: entry.title,
                app_id: entry.app_id,
                badge: entry.badge,
                max_width: entry.vis_w,
                height: DEFAULT_LABEL_HEIGHT,
                selected: !entry.outgoing && overview_selected == Some(entry.id),
                hovered: !entry.outgoing && overview_hovered == Some(entry.id),
            };
            let compiled_label =
                state
                    .ssd_engine
                    .compile_window_label(&spec, &snap.tokens, theme_rev);
            sync_window_label_pass(
                ctx,
                decoration_host,
                scene,
                renderer.as_deref_mut(),
                entry.id,
                &compiled_label,
                &state.ssd_engine,
                &mut updated,
            )
            .map(|surf_id| (surf_id, compiled_label.width, compiled_label.height))
        } else {
            None
        };

        let tab_indicator = if !entry.in_overview
            && let Some(ref tab_spec) = entry.tab_strip
            && let Some(compiled_tab) = state.ssd_engine.compile_tab_indicator(
                tab_spec,
                entry.vis_w,
                entry.vis_h,
                &snap.tokens,
                theme_rev,
            ) {
            sync_tab_indicator_pass(
                ctx,
                decoration_host,
                scene,
                renderer.as_deref_mut(),
                entry.id,
                &compiled_tab,
                &mut updated,
            )
            .map(|surf_id| {
                (
                    surf_id,
                    compiled_tab.offset_x,
                    compiled_tab.offset_y,
                    compiled_tab.width,
                    compiled_tab.height,
                )
            })
        } else {
            None
        };

        next_plans.insert(
            entry.id,
            WindowDecorationPlan {
                client_radii: compiled.client_radii,
                continuous_corners: compiled.continuous_corners,
                underlay,
                overlay,
                label,
                tab_indicator,
            },
        );
    }

    if overview_active {
        let max_hud_width = out_w.saturating_sub(48).max(1);
        if !overview_filter_query.is_empty() {
            let spec = OverviewFilterBarSpec {
                query: overview_filter_query.clone(),
                matched_count: overview_matched_count,
                total_count: overview_total_count,
                workspace: overview_workspace,
                max_width: max_hud_width,
            };
            let compiled_bar =
                state
                    .ssd_engine
                    .compile_overview_filter_bar(&spec, &snap.tokens, theme_rev);
            scene.overview_filter_bar = sync_overview_hud_pass(
                ctx,
                decoration_host,
                scene,
                renderer.as_deref_mut(),
                true,
                &compiled_bar,
                &state.ssd_engine,
                &mut updated,
            )
            .map(|surf_id| (surf_id, compiled_bar.width, compiled_bar.height));
        } else {
            scene.overview_filter_bar = None;
        }

        if overview_matched_count == 0 {
            let spec = OverviewEmptyStateSpec {
                query: overview_filter_query,
                workspace: overview_workspace,
                max_width: max_hud_width,
            };
            let compiled_empty =
                state
                    .ssd_engine
                    .compile_overview_empty_state(&spec, &snap.tokens, theme_rev);
            scene.overview_empty_state = sync_overview_hud_pass(
                ctx,
                decoration_host,
                scene,
                renderer,
                false,
                &compiled_empty,
                &state.ssd_engine,
                &mut updated,
            )
            .map(|surf_id| (surf_id, compiled_empty.width, compiled_empty.height));
        } else {
            scene.overview_empty_state = None;
        }
    } else {
        for removed in decoration_host.clear_overview_huds() {
            scene.decoration_backings.remove(&removed);
        }
        scene.overview_filter_bar = None;
        scene.overview_empty_state = None;
    }

    scene
        .decoration_backings
        .retain(|surf_id, _| match surf_id {
            DecorationSurfaceId::WindowLabel { window_id } => next_plans
                .get(window_id)
                .and_then(|plan| plan.label)
                .is_some_and(|(id, _, _)| id == *surf_id),
            DecorationSurfaceId::TabIndicator { window_id } => next_plans
                .get(window_id)
                .and_then(|plan| plan.tab_indicator)
                .is_some_and(|(id, _, _, _, _)| id == *surf_id),
            DecorationSurfaceId::OverviewFilterBar => scene
                .overview_filter_bar
                .is_some_and(|(id, _, _)| id == *surf_id),
            DecorationSurfaceId::OverviewEmptyState => scene
                .overview_empty_state
                .is_some_and(|(id, _, _)| id == *surf_id),
            DecorationSurfaceId::NineSlicePatch(_)
            | DecorationSurfaceId::WindowNineSlice { .. }
            | DecorationSurfaceId::WindowFullFrame { .. } => true,
        });
    scene.window_decorations = next_plans;
    sync_key.ssd_revision = state.ssd_engine.revision();
    let switched_to_offscreen = started_dmabuf && !decoration_host.prefers_dmabuf();
    scene.last_deco_sync_key =
        (!state.decorations_dirty && !switched_to_offscreen).then_some(sync_key);
    updated
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors explicit VulkanHostContext + decoration/scene/renderer/hud/atlas inputs"
)]
fn sync_overview_hud_pass(
    ctx: &VulkanHostContext,
    decoration_host: &mut DecorationRenderHost,
    scene: &mut SceneRenderState,
    mut renderer: Option<&mut GlesRenderer>,
    is_filter_bar: bool,
    compiled: &CompiledOverviewHud,
    ssd_engine: &SsdEngine,
    updated: &mut bool,
) -> Option<DecorationSurfaceId> {
    let render_once = |host: &mut DecorationRenderHost| {
        if is_filter_bar {
            host.render_overview_filter_bar(
                ctx,
                compiled.cache_key,
                compiled.width,
                compiled.height,
                &compiled.instances,
                ssd_engine.glyph_atlas(),
            )
        } else {
            host.render_overview_empty_state(
                ctx,
                compiled.cache_key,
                compiled.width,
                compiled.height,
                &compiled.instances,
                ssd_engine.glyph_atlas(),
            )
        }
    };

    let draw_meta = match render_once(decoration_host) {
        Ok(meta) => meta,
        Err(err) => {
            let kind = if is_filter_bar {
                "overview filter bar"
            } else {
                "overview empty-state"
            };
            warn!(error = %err, "failed to render {kind} Rune HUD pill");
            return None;
        }
    };

    if sync_decoration_backing(
        decoration_host,
        scene,
        renderer.as_deref_mut(),
        draw_meta,
        updated,
    ) {
        return Some(draw_meta.surface_id);
    }

    if decoration_host.prefers_dmabuf() {
        decoration_host.switch_to_offscreen();
        scene.decoration_backings.clear();
        let retry_meta = render_once(decoration_host).ok()?;
        if sync_decoration_backing(decoration_host, scene, renderer, retry_meta, updated) {
            return Some(retry_meta.surface_id);
        }
    }

    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors explicit VulkanHostContext + decoration/scene/renderer/label/atlas inputs"
)]
fn sync_window_label_pass(
    ctx: &VulkanHostContext,
    decoration_host: &mut DecorationRenderHost,
    scene: &mut SceneRenderState,
    mut renderer: Option<&mut GlesRenderer>,
    window_id: WindowId,
    compiled: &CompiledWindowLabel,
    ssd_engine: &SsdEngine,
    updated: &mut bool,
) -> Option<DecorationSurfaceId> {
    let draw_meta = match decoration_host.render_window_label(
        ctx,
        window_id,
        compiled.cache_key,
        compiled.width,
        compiled.height,
        &compiled.instances,
        ssd_engine.glyph_atlas(),
    ) {
        Ok(meta) => meta,
        Err(err) => {
            warn!(error = %err, "failed to render overview Rune window label pill");
            return None;
        }
    };

    if sync_decoration_backing(
        decoration_host,
        scene,
        renderer.as_deref_mut(),
        draw_meta,
        updated,
    ) {
        return Some(draw_meta.surface_id);
    }

    if decoration_host.prefers_dmabuf() {
        decoration_host.switch_to_offscreen();
        scene.decoration_backings.clear();
        let retry_meta = decoration_host
            .render_window_label(
                ctx,
                window_id,
                compiled.cache_key,
                compiled.width,
                compiled.height,
                &compiled.instances,
                ssd_engine.glyph_atlas(),
            )
            .ok()?;
        if sync_decoration_backing(decoration_host, scene, renderer, retry_meta, updated) {
            return Some(retry_meta.surface_id);
        }
    }

    None
}

fn sync_tab_indicator_pass(
    ctx: &VulkanHostContext,
    decoration_host: &mut DecorationRenderHost,
    scene: &mut SceneRenderState,
    mut renderer: Option<&mut GlesRenderer>,
    window_id: WindowId,
    compiled: &CompiledTabIndicator,
    updated: &mut bool,
) -> Option<DecorationSurfaceId> {
    let draw_meta = match decoration_host.render_tab_indicator(
        ctx,
        window_id,
        compiled.cache_key,
        compiled.width,
        compiled.height,
        &compiled.instances,
    ) {
        Ok(meta) => meta,
        Err(err) => {
            warn!(error = %err, "failed to render Rune tab strip indicator");
            return None;
        }
    };

    if sync_decoration_backing(
        decoration_host,
        scene,
        renderer.as_deref_mut(),
        draw_meta,
        updated,
    ) {
        return Some(draw_meta.surface_id);
    }

    if decoration_host.prefers_dmabuf() {
        decoration_host.switch_to_offscreen();
        scene.decoration_backings.clear();
        let retry_meta = decoration_host
            .render_tab_indicator(
                ctx,
                window_id,
                compiled.cache_key,
                compiled.width,
                compiled.height,
                &compiled.instances,
            )
            .ok()?;
        if sync_decoration_backing(decoration_host, scene, renderer, retry_meta, updated) {
            return Some(retry_meta.surface_id);
        }
    }

    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors explicit VulkanHostContext + decoration/scene/renderer/pass/transition inputs"
)]
fn sync_single_decoration_pass(
    ctx: &VulkanHostContext,
    decoration_host: &mut DecorationRenderHost,
    scene: &mut SceneRenderState,
    mut renderer: Option<&mut GlesRenderer>,
    window_id: WindowId,
    pass: &CompiledPass,
    is_transitioning: bool,
    updated: &mut bool,
) -> Option<DecorationSurfaceId> {
    let gradient_draws: Vec<GradientRingDraw> = pass
        .gradient_effects
        .iter()
        .map(|eff| GradientRingDraw {
            rect: eff.rect,
            radii: eff.radii,
            widths: eff.widths,
            is_conic: eff.kind == GradientKind::Conic,
            angle_rad: eff.angle_rad,
            stop_count: eff.stop_count,
            stops: eff.stops,
        })
        .collect();

    let pass_tag = match pass.pass {
        DecorationPass::Underlay => 0_u8,
        DecorationPass::Overlay => 1_u8,
    };

    let draw_meta = match pass.mode {
        RenderMode::NineSlice {
            patch_width,
            patch_height,
            cache_key,
            ..
        } if is_transitioning => match decoration_host.render_window_nine_slice(
            ctx,
            window_id,
            pass_tag,
            cache_key,
            patch_width,
            patch_height,
            &pass.instances,
            &gradient_draws,
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to render transient per-window 9-slice Rune decoration"
                );
                return None;
            }
        },
        RenderMode::NineSlice {
            patch_width,
            patch_height,
            cache_key,
            ..
        } => match decoration_host.ensure_nine_slice_patch(
            ctx,
            cache_key,
            patch_width,
            patch_height,
            &pass.instances,
            &gradient_draws,
        ) {
            Ok((meta, evicted)) => {
                for id in evicted {
                    scene.decoration_backings.remove(&id);
                }
                meta
            }
            Err(err) => {
                warn!(error = %err, "failed to render 9-slice Rune decoration patch");
                return None;
            }
        },
        RenderMode::FullFrame {
            width,
            height,
            cache_key,
            ..
        } => match decoration_host.render_window_full_frame(
            ctx,
            window_id,
            pass_tag,
            cache_key,
            width,
            height,
            &pass.instances,
            &gradient_draws,
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render full-frame Rune window decoration");
                return None;
            }
        },
    };

    if sync_decoration_backing(
        decoration_host,
        scene,
        renderer.as_deref_mut(),
        draw_meta,
        updated,
    ) {
        return Some(draw_meta.surface_id);
    }

    // If DMA-BUF import failed on this EGL driver, switch DecorationRenderHost to Offscreen
    // RGBA8 readback transparently and retry once.
    if decoration_host.prefers_dmabuf() {
        decoration_host.switch_to_offscreen();
        scene.decoration_backings.clear();
        let retry_meta = match pass.mode {
            RenderMode::NineSlice {
                patch_width,
                patch_height,
                cache_key,
                ..
            } if is_transitioning => decoration_host
                .render_window_nine_slice(
                    ctx,
                    window_id,
                    pass_tag,
                    cache_key,
                    patch_width,
                    patch_height,
                    &pass.instances,
                    &gradient_draws,
                )
                .ok(),
            RenderMode::NineSlice {
                patch_width,
                patch_height,
                cache_key,
                ..
            } => decoration_host
                .ensure_nine_slice_patch(
                    ctx,
                    cache_key,
                    patch_width,
                    patch_height,
                    &pass.instances,
                    &gradient_draws,
                )
                .ok()
                .map(|(m, _)| m),
            RenderMode::FullFrame {
                width,
                height,
                cache_key,
                ..
            } => decoration_host
                .render_window_full_frame(
                    ctx,
                    window_id,
                    pass_tag,
                    cache_key,
                    width,
                    height,
                    &pass.instances,
                    &gradient_draws,
                )
                .ok(),
        }?;
        if sync_decoration_backing(decoration_host, scene, renderer, retry_meta, updated) {
            return Some(retry_meta.surface_id);
        }
    }

    None
}

fn sync_decoration_backing(
    decoration_host: &DecorationRenderHost,
    scene: &mut SceneRenderState,
    renderer: Option<&mut GlesRenderer>,
    meta: DecorationDrawOutput,
    updated: &mut bool,
) -> bool {
    let has_backing = scene.decoration_backings.contains_key(&meta.surface_id);
    if !meta.rendered && has_backing {
        return true;
    }

    let Some(output) = decoration_host.output(meta.surface_id) else {
        return has_backing;
    };

    match output {
        PanelRenderOutput::Dmabuf(exported) => {
            let same_gen = matches!(
                scene.decoration_backings.get(&meta.surface_id),
                Some(ShellPanelBacking::Dmabuf {
                    target_generation,
                    ..
                }) if *target_generation == meta.target_generation
            );
            if same_gen {
                if let Some(ShellPanelBacking::Dmabuf { buffer, .. }) =
                    scene.decoration_backings.get_mut(&meta.surface_id)
                {
                    let mut ctx = buffer.render();
                    let _ =
                        ctx.draw(
                            |tex| -> Result<
                                Vec<Rectangle<i32, BufferCoord>>,
                                std::convert::Infallible,
                            > {
                                Ok(vec![Rectangle::from_size(tex.size())])
                            },
                        );
                }
                *updated = true;
                true
            } else {
                let Some(renderer) = renderer else {
                    return false;
                };
                match import_exported_dmabuf_texture(renderer, exported) {
                    Ok(tex) => {
                        update_backing_dmabuf(
                            &mut scene.decoration_backings,
                            meta.surface_id,
                            meta.target_generation,
                            renderer,
                            tex,
                        );
                        *updated = true;
                        true
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "failed to import decoration DMA-BUF into GlesRenderer; switching to Offscreen RGBA8"
                        );
                        false
                    }
                }
            }
        }
        PanelRenderOutput::Pixels {
            width,
            height,
            rgba,
        } => {
            update_backing_pixels(
                &mut scene.decoration_backings,
                meta.surface_id,
                *width,
                *height,
                rgba,
            );
            *updated = true;
            true
        }
    }
}

fn update_backing_dmabuf<K: Eq + std::hash::Hash>(
    map: &mut HashMap<K, ShellPanelBacking>,
    key: K,
    target_generation: u64,
    renderer: &GlesRenderer,
    texture: GlesTexture,
) {
    if let Some(ShellPanelBacking::Dmabuf {
        buffer,
        texture: stored_tex,
        target_generation: cur_gen,
        commit,
    }) = map.get_mut(&key)
    {
        *stored_tex = texture.clone();
        buffer.update_from_texture(renderer, texture, 1, Transform::Normal, None);
        *cur_gen = target_generation;
        commit.increment();
        let mut ctx = buffer.render();
        let _ = ctx.draw(
            |tex| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                Ok(vec![Rectangle::from_size(tex.size())])
            },
        );
    } else {
        let stored_tex = texture.clone();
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
        let mut commit = CommitCounter::default();
        commit.increment();
        map.insert(
            key,
            ShellPanelBacking::Dmabuf {
                buffer,
                texture: stored_tex,
                target_generation,
                commit,
            },
        );
    }
}

fn update_backing_pixels<K: Copy + Eq + std::hash::Hash>(
    map: &mut HashMap<K, ShellPanelBacking>,
    key: K,
    width: u32,
    height: u32,
    rgba: &[u8],
) {
    let w = i32::try_from(width.max(1)).unwrap_or(1);
    let h = i32::try_from(height.max(1)).unwrap_or(1);
    let needs_new = !matches!(map.get(&key), Some(ShellPanelBacking::Memory { .. }));
    if needs_new {
        let buffer = MemoryRenderBuffer::new(Fourcc::Abgr8888, (w, h), 1, Transform::Normal, None);
        map.insert(
            key,
            ShellPanelBacking::Memory {
                buffer,
                texture: None,
                width: width.max(1),
                height: height.max(1),
                commit: CommitCounter::default(),
            },
        );
    }
    if let Some(ShellPanelBacking::Memory {
        buffer,
        width: cur_w,
        height: cur_h,
        commit,
        ..
    }) = map.get_mut(&key)
    {
        commit.increment();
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

fn clip_physical_rect(
    raw: Rectangle<i32, Physical>,
    clip: Option<Rectangle<i32, Physical>>,
) -> Option<Rectangle<i32, Physical>> {
    match clip {
        Some(vp) => raw
            .intersection(vp)
            .filter(|r| r.size.w > 0 && r.size.h > 0),
        None => Some(raw),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "decoration quad submission takes renderer, backing, src/dst geometry, alpha, and optional slide viewport clip"
)]
fn push_decoration_subquad(
    elements: &mut Vec<KylverRenderElement>,
    renderer: &mut GlesRenderer,
    backing: &ShellPanelBacking,
    mut src: Rectangle<f64, Logical>,
    mut dst_pos: (f64, f64),
    mut dst_size: (i32, i32),
    alpha: f32,
    viewport_clip: Option<Rectangle<i32, Physical>>,
) -> anyhow::Result<()> {
    if dst_size.0 <= 0 || dst_size.1 <= 0 || src.size.w <= 0.0 || src.size.h <= 0.0 {
        return Ok(());
    }
    if let Some(vp) = viewport_clip {
        let dst_rect = Rectangle::<i32, Physical>::new(
            (dst_pos.0.round() as i32, dst_pos.1.round() as i32).into(),
            dst_size.into(),
        );
        let Some(clipped) = dst_rect.intersection(vp) else {
            return Ok(());
        };
        if clipped.size.w <= 0 || clipped.size.h <= 0 {
            return Ok(());
        }
        if clipped != dst_rect {
            let fx = f64::from(clipped.loc.x - dst_rect.loc.x) / f64::from(dst_rect.size.w);
            let fy = f64::from(clipped.loc.y - dst_rect.loc.y) / f64::from(dst_rect.size.h);
            let fw = f64::from(clipped.size.w) / f64::from(dst_rect.size.w);
            let fh = f64::from(clipped.size.h) / f64::from(dst_rect.size.h);
            src = Rectangle::<f64, Logical>::new(
                (src.loc.x + src.size.w * fx, src.loc.y + src.size.h * fy).into(),
                (src.size.w * fw, src.size.h * fh).into(),
            );
            dst_pos = (f64::from(clipped.loc.x), f64::from(clipped.loc.y));
            dst_size = (clipped.size.w, clipped.size.h);
        }
    }
    let size = smithay::utils::Size::<i32, Logical>::from(dst_size);
    match backing {
        ShellPanelBacking::Dmabuf { buffer, .. } => {
            let elem = TextureRenderElement::from_texture_render_buffer(
                dst_pos,
                buffer,
                Some(alpha),
                Some(src),
                Some(size),
                Kind::Unspecified,
            );
            elements.push(KylverRenderElement::Texture(elem));
        }
        ShellPanelBacking::Memory { buffer, .. } => {
            let elem = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                dst_pos,
                buffer,
                Some(alpha),
                Some(src),
                Some(size),
                Kind::Unspecified,
            )
            .map_err(|err| {
                anyhow::anyhow!("failed to prepare Rune decoration render element: {err}")
            })?;
            elements.push(KylverRenderElement::Memory(elem));
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "decoration pass submission takes elements, renderer, scene, surface/mode, window rect, alpha, and optional slide viewport clip"
)]
fn push_decoration_pass_elements(
    elements: &mut Vec<KylverRenderElement>,
    renderer: &mut GlesRenderer,
    scene: &SceneRenderState,
    surface_id: DecorationSurfaceId,
    mode: RenderMode,
    window_rect: Rectangle<i32, Physical>,
    alpha: f32,
    viewport_clip: Option<Rectangle<i32, Physical>>,
) -> anyhow::Result<()> {
    let Some(backing) = scene.decoration_backings.get(&surface_id) else {
        return Ok(());
    };
    let x = window_rect.loc.x;
    let y = window_rect.loc.y;
    let vis_w = window_rect.size.w;
    let vis_h = window_rect.size.h;

    match mode {
        RenderMode::NineSlice {
            patch_width,
            patch_height,
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            bleed,
            ..
        } => {
            let ox = x - bleed.left as i32;
            let oy = y - bleed.top as i32;
            let ow = vis_w + (bleed.left + bleed.right) as i32;
            let oh = vis_h + (bleed.top + bleed.bottom) as i32;
            let sl = slice_left as i32;
            let st = slice_top as i32;
            let sr = slice_right as i32;
            let sb = slice_bottom as i32;
            let pw = patch_width as i32;
            let ph = patch_height as i32;
            let mid_src_w = (pw - sl - sr).max(1);
            let mid_src_h = (ph - st - sb).max(1);
            let mid_dst_w = ow - sl - sr;
            let mid_dst_h = oh - st - sb;

            let rect_f = |sx: i32, sy: i32, sw: i32, sh: i32| {
                Rectangle::<f64, Logical>::new(
                    (f64::from(sx), f64::from(sy)).into(),
                    (f64::from(sw), f64::from(sh)).into(),
                )
            };

            // 8 non-overlapping corner + edge quads (center intentionally omitted: 0 interior overdraw)
            let slices = [
                // Top-left corner
                (
                    rect_f(0, 0, sl, st),
                    (f64::from(ox), f64::from(oy)),
                    (sl, st),
                ),
                // Top edge
                (
                    rect_f(sl, 0, mid_src_w, st),
                    (f64::from(ox + sl), f64::from(oy)),
                    (mid_dst_w, st),
                ),
                // Top-right corner
                (
                    rect_f(pw - sr, 0, sr, st),
                    (f64::from(ox + ow - sr), f64::from(oy)),
                    (sr, st),
                ),
                // Left edge
                (
                    rect_f(0, st, sl, mid_src_h),
                    (f64::from(ox), f64::from(oy + st)),
                    (sl, mid_dst_h),
                ),
                // Right edge
                (
                    rect_f(pw - sr, st, sr, mid_src_h),
                    (f64::from(ox + ow - sr), f64::from(oy + st)),
                    (sr, mid_dst_h),
                ),
                // Bottom-left corner
                (
                    rect_f(0, ph - sb, sl, sb),
                    (f64::from(ox), f64::from(oy + oh - sb)),
                    (sl, sb),
                ),
                // Bottom edge
                (
                    rect_f(sl, ph - sb, mid_src_w, sb),
                    (f64::from(ox + sl), f64::from(oy + oh - sb)),
                    (mid_dst_w, sb),
                ),
                // Bottom-right corner
                (
                    rect_f(pw - sr, ph - sb, sr, sb),
                    (f64::from(ox + ow - sr), f64::from(oy + oh - sb)),
                    (sr, sb),
                ),
            ];
            for (src, dst_pos, dst_size) in slices {
                push_decoration_subquad(
                    elements,
                    renderer,
                    backing,
                    src,
                    dst_pos,
                    dst_size,
                    alpha,
                    viewport_clip,
                )?;
            }
        }
        RenderMode::FullFrame {
            width,
            height,
            bleed,
            ..
        } => {
            let ox = x - bleed.left as i32;
            let oy = y - bleed.top as i32;
            let cw = width as i32;
            let ch = height as i32;
            let src = Rectangle::<f64, Logical>::new(
                (0.0, 0.0).into(),
                (f64::from(cw), f64::from(ch)).into(),
            );
            push_decoration_subquad(
                elements,
                renderer,
                backing,
                src,
                (f64::from(ox), f64::from(oy)),
                (cw, ch),
                alpha,
                viewport_clip,
            )?;
        }
    }
    Ok(())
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
    elements: &mut Vec<KylverRenderElement>,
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

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors rounded and cropped surface submission parameters in step 5b"
)]
fn push_rune_surface_elements(
    elements: &mut Vec<KylverRenderElement>,
    renderer: &mut GlesRenderer,
    wl_surface: &WlSurface,
    backing: &ShellPanelBacking,
    origin: (i32, i32),
    pose_scale: f64,
    surface_scale: Scale<f64>,
    alpha: f32,
    clip_rect: Rectangle<i32, Physical>,
    client_radii: [f32; 4],
    continuous_corners: bool,
    rounded_prog: Option<&GlesTexProgram>,
) -> anyhow::Result<()> {
    let rounded_source = match backing {
        ShellPanelBacking::Dmabuf {
            texture, commit, ..
        } => Some((texture, *commit)),
        ShellPanelBacking::Memory {
            texture: Some(texture),
            commit,
            ..
        } => Some((texture, *commit)),
        ShellPanelBacking::Memory { texture: None, .. } => None,
    };

    if let (Some(prog), Some((texture, commit))) = (rounded_prog, rounded_source) {
        let tex_size = texture.size();
        let dst_w = (f64::from(tex_size.w) * pose_scale).round() as i32;
        let dst_h = (f64::from(tex_size.h) * pose_scale).round() as i32;
        if dst_w <= 0 || dst_h <= 0 {
            return Ok(());
        }
        let full_dst = Rectangle::<i32, Physical>::new(origin.into(), (dst_w, dst_h).into());
        let Some(cropped_dst) = full_dst.intersection(clip_rect) else {
            return Ok(());
        };
        if cropped_dst.size.w <= 0 || cropped_dst.size.h <= 0 {
            return Ok(());
        }
        let frac_x = f64::from(cropped_dst.loc.x - full_dst.loc.x) / f64::from(full_dst.size.w);
        let frac_y = f64::from(cropped_dst.loc.y - full_dst.loc.y) / f64::from(full_dst.size.h);
        let frac_w = f64::from(cropped_dst.size.w) / f64::from(full_dst.size.w);
        let frac_h = f64::from(cropped_dst.size.h) / f64::from(full_dst.size.h);
        let buf_src = Rectangle::<f64, BufferCoord>::new(
            (
                f64::from(tex_size.w) * frac_x,
                f64::from(tex_size.h) * frac_y,
            )
                .into(),
            (
                f64::from(tex_size.w) * frac_w,
                f64::from(tex_size.h) * frac_h,
            )
                .into(),
        );
        elements.push(KylverRenderElement::Rounded(RoundedTextureElement::new(
            Id::from_wayland_resource(wl_surface),
            commit,
            None,
            texture.clone(),
            [1.0, 1.0, 1.0, 1.0],
            buf_src,
            cropped_dst,
            Transform::Normal,
            alpha,
            Kind::Unspecified,
            clip_rect,
            client_radii,
            continuous_corners,
            prog.clone(),
        )));
        return Ok(());
    }

    let pos = (f64::from(origin.0), f64::from(origin.1));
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
            let scaled = RescaleRenderElement::from_element(elem, origin.into(), surface_scale);
            if let Some(cropped) = CropRenderElement::from_element(scaled, 1.0, clip_rect) {
                elements.push(KylverRenderElement::Crossfade(cropped));
            }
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
                anyhow::anyhow!("failed to prepare kylver_rune_surface_v1 render element: {err}")
            })?;
            let scaled = RescaleRenderElement::from_element(elem, origin.into(), surface_scale);
            if let Some(cropped) = CropRenderElement::from_element(scaled, 1.0, clip_rect) {
                elements.push(KylverRenderElement::RuneMemory(cropped));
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
) -> anyhow::Result<Vec<KylverRenderElement>> {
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
) -> anyhow::Result<Vec<KylverRenderElement>> {
    let now = Instant::now();
    let mut elements = Vec::new();
    let isolating_window = options.only_window.is_some();
    let overview_active = state.core.is_overview_active();

    // 1. Pointer cursor (topmost on bare-metal TTY outputs). Honors client cursor surfaces,
    // hidden cursors (e.g. fullscreen YouTube), and active FPS pointer locks while keeping our
    // software cursor visible over the Start Menu, exclusive shell overlay, or overview mode.
    if options.include_cursor
        && let Some(cursor) = cursor_buffer
    {
        let force_default_cursor = state.shell.has_visible_overlay_or_launcher() || overview_active;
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

    struct OrderedWindow {
        id: WindowId,
        pose: kylver_core::WindowPose,
        committed_size: Size,
        fullscreen: bool,
        outgoing: bool,
        in_overview: bool,
    }

    let ordered: Vec<OrderedWindow> = state
        .reconciler
        .visible_windows(&state.core)
        .into_iter()
        .rev()
        .filter(|entry| options.only_window.is_none_or(|target| entry.id == target))
        .filter_map(|entry| {
            if entry.pose.hidden || entry.pose.opacity <= 0.01 {
                return None;
            }
            let win = state.core.window(entry.id)?;
            Some(OrderedWindow {
                id: entry.id,
                pose: entry.pose,
                committed_size: win.committed_size,
                fullscreen: win.fullscreen,
                outgoing: entry.outgoing,
                in_overview: entry.in_overview,
            })
        })
        .collect();

    // 3a. XWayland override-redirect windows (Steam dropdown menus, tooltips, popups) rendered
    // front-to-back ABOVE all managed windows and the top bar, unclipped at their exact X11 coords.
    // Suppressed while overview mode is active so overview cards stay unobstructed.
    if !isolating_window && !overview_active {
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
    // ABOVE all windows and the top bar, unclipped by parent window bounds. Suppressed in overview
    // and for outgoing workspaces sliding off-screen.
    if !overview_active {
        for item in &ordered {
            if item.outgoing {
                continue;
            }
            let win_id = item.id;
            let pose = &item.pose;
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
                let popup_elems = render_elements_from_surface_tree::<
                    _,
                    WaylandSurfaceRenderElement<GlesRenderer>,
                >(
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

    let out = state.core.output_size();
    let out_w = out.width.max(1);
    let out_h = out.height.max(1);
    let out_h_f = out_h as f32;
    let top_inset = state.core.top_inset().max(0);
    let is_workspace_sliding = state.reconciler.is_workspace_sliding();

    // 4b. In-compositor overview live-filter bar and centered empty-state HUD pills rendered
    // above managed windows and below cursor / Overlay / Top / Bar shell layers.
    if overview_active && !isolating_window {
        let ov = state.core.overview();
        let has_filter_bar = !ov.filter_query.is_empty();

        if has_filter_bar
            && let Some((surf_id, bar_w, bar_h)) = scene.overview_filter_bar
            && let Some(backing) = scene.decoration_backings.get(&surf_id)
        {
            let bw = i32::try_from(bar_w).unwrap_or(1).max(1);
            let bh = i32::try_from(bar_h).unwrap_or(1).max(1);
            let bar_x = (out_w - bw) / 2;
            let bar_y = top_inset + OVERVIEW_FILTER_BAR_TOP_MARGIN;
            let src = Rectangle::<f64, Logical>::new(
                (0.0, 0.0).into(),
                (f64::from(bw), f64::from(bh)).into(),
            );
            push_decoration_subquad(
                &mut elements,
                renderer,
                backing,
                src,
                (f64::from(bar_x), f64::from(bar_y)),
                (bw, bh),
                1.0,
                None,
            )?;
        }

        if ov.items.is_empty()
            && let Some((surf_id, empty_w, empty_h)) = scene.overview_empty_state
            && let Some(backing) = scene.decoration_backings.get(&surf_id)
        {
            let ew = i32::try_from(empty_w).unwrap_or(1).max(1);
            let eh = i32::try_from(empty_h).unwrap_or(1).max(1);
            let top_hud_inset = if has_filter_bar {
                OVERVIEW_FILTER_HUD_INSET.round() as i32
            } else {
                0
            };
            let stage_top = top_inset + top_hud_inset;
            let stage_h = (out_h - stage_top).max(eh);
            let empty_x = (out_w - ew) / 2;
            let empty_y = stage_top + (stage_h - eh) / 2;
            let src = Rectangle::<f64, Logical>::new(
                (0.0, 0.0).into(),
                (f64::from(ew), f64::from(eh)).into(),
            );
            push_decoration_subquad(
                &mut elements,
                renderer,
                backing,
                src,
                (f64::from(empty_x), f64::from(empty_y)),
                (ew, eh),
                1.0,
                None,
            )?;
        }
    }

    // Optional scroll drag drop-zone preview (rendered above tiled windows and below the grabbed
    // window).
    let drop_preview_rect = if !isolating_window && !overview_active {
        state.core.drop_preview().map(|preview| {
            Rectangle::<i32, Physical>::new(
                (preview.x.round() as i32, preview.y.round() as i32).into(),
                (
                    (preview.width.round() as i32).max(1),
                    (preview.height.round() as i32).max(1),
                )
                    .into(),
            )
        })
    } else {
        None
    };
    let drop_preview_color = if drop_preview_rect.is_some() {
        let accent = state.theme_store.snapshot().tokens.border.accent;
        Color32F::new(accent.r, accent.g, accent.b, DROP_PREVIEW_ALPHA)
    } else {
        Color32F::new(0.0, 0.0, 0.0, 0.0)
    };
    let mut drop_preview_emitted = false;

    // 5. Managed windows in front-to-back order (active workspace slots in front of outgoing
    // sliding workspace slots).
    for item in ordered {
        let win_id = item.id;
        let pose = item.pose;
        let committed_size = item.committed_size;
        let is_fullscreen = item.fullscreen;

        let vis_w_f = (pose.rect.width * pose.scale).max(1.0);
        let vis_h_f = (pose.rect.height * pose.scale).max(1.0);
        let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
        let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;

        let label_pad = if item.in_overview {
            (OVERVIEW_LABEL_GAP + DEFAULT_LABEL_HEIGHT as i32) as f32
        } else {
            0.0
        };
        if vis_y_f + vis_h_f + label_pad < 0.0 || vis_y_f > out_h_f {
            continue;
        }

        let x = vis_x_f.round() as i32;
        let y = vis_y_f.round() as i32;
        let vis_w = (vis_w_f.round() as i32).max(1);
        let vis_h = (vis_h_f.round() as i32).max(1);
        let window_rect = Rectangle::<i32, Physical>::new((x, y).into(), (vis_w, vis_h).into());

        // Clip sliding workspace windows (including outgoing fullscreen windows), decorations, and
        // labels below `top_inset` whenever the top status bar is visible (`!has_fullscreen`).
        let viewport_clip =
            if is_workspace_sliding && top_inset > 0 && !has_fullscreen && !isolating_window {
                Some(Rectangle::<i32, Physical>::new(
                    (0, top_inset).into(),
                    (out_w, (out_h - top_inset).max(1)).into(),
                ))
            } else {
                None
            };
        let clip_rect_opt = clip_physical_rect(window_rect, viewport_clip);

        let deco_plan = scene.window_decorations.get(&win_id).copied();

        // 5a-0. Overview per-window label pill centered directly beneath the live spring-reconciled
        // card rect (0-frame lag at 120 Hz), or Niri-style tab strip indicator above the border.
        if item.in_overview
            && let Some(plan) = deco_plan
            && let Some((label_surf_id, label_w, label_h)) = plan.label
            && let Some(backing) = scene.decoration_backings.get(&label_surf_id)
        {
            let lw = i32::try_from(label_w).unwrap_or(1).max(1);
            let lh = i32::try_from(label_h).unwrap_or(1).max(1);
            let label_x = x + (vis_w - lw) / 2;
            let label_y = y + vis_h + OVERVIEW_LABEL_GAP;
            let src = Rectangle::<f64, Logical>::new(
                (0.0, 0.0).into(),
                (f64::from(lw), f64::from(lh)).into(),
            );
            push_decoration_subquad(
                &mut elements,
                renderer,
                backing,
                src,
                (f64::from(label_x), f64::from(label_y)),
                (lw, lh),
                pose.opacity,
                viewport_clip,
            )?;
        } else if !item.in_overview
            && let Some(plan) = deco_plan
            && let Some((tab_surf_id, off_x, off_y, tab_w, tab_h)) = plan.tab_indicator
            && let Some(backing) = scene.decoration_backings.get(&tab_surf_id)
        {
            let tw = i32::try_from(tab_w).unwrap_or(1).max(1);
            let th = i32::try_from(tab_h).unwrap_or(1).max(1);
            let src = Rectangle::<f64, Logical>::new(
                (0.0, 0.0).into(),
                (f64::from(tw), f64::from(th)).into(),
            );
            push_decoration_subquad(
                &mut elements,
                renderer,
                backing,
                src,
                (f64::from(x + off_x), f64::from(y + off_y)),
                (tw, th),
                pose.opacity,
                viewport_clip,
            )?;
        }

        // 5a. Overlay Rune decoration pass (borders + inner rim glow), or fallback solid 4-edge
        // border strips when Vulkan SSD decorations are unavailable.
        if let Some(plan) = deco_plan {
            if let Some((surf_id, mode)) = plan.overlay {
                push_decoration_pass_elements(
                    &mut elements,
                    renderer,
                    scene,
                    surf_id,
                    mode,
                    window_rect,
                    pose.opacity,
                    viewport_clip,
                )?;
            }
        } else if !is_fullscreen {
            let (border_color, b) = if !item.outgoing && grabbed_id == Some(win_id) {
                (GRABBED_BORDER, ACTIVE_BORDER_WIDTH_PX)
            } else if !item.outgoing && drop_target_id == Some(win_id) {
                (DROP_TARGET_BORDER, ACTIVE_BORDER_WIDTH_PX)
            } else if !item.outgoing && focused_id == Some(win_id) {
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
            for (edge_id, raw_rect) in edge_ids.iter().zip(border_rects) {
                let Some(rect) = clip_physical_rect(raw_rect, viewport_clip) else {
                    continue;
                };
                elements.push(KylverRenderElement::Solid(SolidColorRenderElement::new(
                    edge_id.clone(),
                    rect,
                    CommitCounter::default(),
                    border_color,
                    Kind::Unspecified,
                )));
            }
        }

        if let Some(clip_rect) = clip_rect_opt {
            // 1:1 native pixel sampling: honor only explicit `pose.scale` (1.0 during resizes).
            let pose_scale = f64::from(pose.scale.clamp(0.05, 8.0));
            let surface_scale = Scale::from((pose_scale, pose_scale));

            let raw_client_radii = deco_plan.map_or([0.0; 4], |p| p.client_radii);
            let mut client_radii = if pose.scale < 0.999 {
                let r_scale = pose.scale.clamp(0.35, 1.0);
                raw_client_radii.map(|r| r * r_scale)
            } else {
                raw_client_radii
            };
            if clip_rect.loc.y > window_rect.loc.y {
                client_radii[0] = 0.0;
                client_radii[1] = 0.0;
            }
            if clip_rect.loc.y + clip_rect.size.h < window_rect.loc.y + window_rect.size.h {
                client_radii[2] = 0.0;
                client_radii[3] = 0.0;
            }
            let continuous_corners = deco_plan.is_some_and(|p| p.continuous_corners);
            let wants_rounded_client =
                !is_fullscreen && client_radii.iter().copied().fold(0.0_f32, f32::max) > 0.5;
            let rounded_prog = if wants_rounded_client {
                scene.rounded_corner_program(renderer)
            } else {
                None
            };
            let solid_white_tex = if rounded_prog.is_some() {
                scene.solid_white_texture(renderer)
            } else {
                None
            };

            // 5b. Render live client surface tree anchored by subtracting any Wayland CSD window
            // geometry offset (scaled by `pose_scale`) so Chromium / GTK4 content sits flush inside
            // `clip_rect` even when zoomed out in overview mode.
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
                surf_x = x - (f64::from(geo_offset.x) * pose_scale).round() as i32;
                surf_y = y - (f64::from(geo_offset.y) * pose_scale).round() as i32;

                if let ManagedWindow::Wayland(_) = window
                    && let Some(rune_surf) = state.rune_surfaces.surface(&wl_surface.id())
                {
                    let surf_alpha = (pose.opacity
                        * (f32::from(rune_surf.last_glass.opacity_u8) / 255.0))
                        .clamp(0.0, 1.0);
                    if let Some(backing) = scene.shell_panels.get(&rune_surf.id) {
                        push_rune_surface_elements(
                            &mut live_surfaces,
                            renderer,
                            &wl_surface,
                            backing,
                            (surf_x, surf_y),
                            pose_scale,
                            surface_scale,
                            surf_alpha,
                            clip_rect,
                            client_radii,
                            continuous_corners,
                            rounded_prog.as_ref(),
                        )?;
                    }
                } else {
                    let rounded_elems = rounded_prog.as_ref().and_then(|prog| {
                        build_rounded_surface_tree(
                            renderer,
                            &wl_surface,
                            (surf_x, surf_y).into(),
                            pose_scale,
                            pose.opacity,
                            clip_rect,
                            client_radii,
                            continuous_corners,
                            solid_white_tex.as_ref(),
                            prog,
                        )
                    });

                    if let Some(rounded) = rounded_elems {
                        for elem in rounded {
                            live_surfaces.push(KylverRenderElement::Rounded(elem));
                        }
                    } else {
                        let raw_surfaces = render_elements_from_surface_tree::<
                            _,
                            WaylandSurfaceRenderElement<GlesRenderer>,
                        >(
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
                            if let Some(cropped) =
                                CropRenderElement::from_element(scaled, 1.0, clip_rect)
                            {
                                live_surfaces.push(KylverRenderElement::Surface(cropped));
                            }
                        }
                    }

                    // Capture zero-copy Arc<GlesTexture> + Wayland `Buffer` snapshot only for single-surface
                    // windows when the client committed a new buffer or size. Multi-subsurface trees (such
                    // as Chromium with delegated overlays) cannot be represented by the root texture alone,
                    // and retaining the `Buffer` guarantees resize crossfades never sample a released DMA-BUF.
                    if surface_has_subsurfaces(&wl_surface) {
                        scene.clear_snapshot(win_id);
                    } else {
                        let ctx_id = renderer.context_id();
                        let current_commit =
                            with_renderer_surface_state(&wl_surface, |rs| rs.current_commit());
                        if let Some(commit) = current_commit
                            && !scene.snapshot_matches_commit(win_id, commit, committed_size)
                        {
                            let current_tex = with_renderer_surface_state(&wl_surface, |rs| {
                                let tex = rs.texture::<GlesTexture>(ctx_id)?.clone();
                                let wl_buf = rs.buffer()?.clone();
                                Some((tex, wl_buf, rs.buffer_scale().max(1), rs.buffer_transform()))
                            })
                            .flatten();
                            if let Some((tex, wl_buf, buf_scale, buf_transform)) = current_tex {
                                let tex_buf = TextureBuffer::from_texture(
                                    renderer,
                                    tex,
                                    buf_scale,
                                    buf_transform,
                                    None,
                                );
                                scene.update_snapshot(
                                    win_id,
                                    commit,
                                    committed_size,
                                    tex_buf,
                                    wl_buf,
                                    now,
                                );
                            } else {
                                scene.clear_snapshot(win_id);
                            }
                        }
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
            let pad_strips = compute_pad_strips(window_rect, committed_size, pose.scale);
            for (pad_id, maybe_rect) in pad_ids.iter().zip(pad_strips) {
                if let Some(raw_rect) = maybe_rect
                    && let Some(rect) = clip_physical_rect(raw_rect, viewport_clip)
                {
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

        // 5f. Underlay Rune decoration pass (drop shadows + outer glow) cleanly behind this
        // window's surface and above all lower-z windows and the desktop backdrop.
        if let Some(plan) = deco_plan
            && let Some((surf_id, mode)) = plan.underlay
        {
            push_decoration_pass_elements(
                &mut elements,
                renderer,
                scene,
                surf_id,
                mode,
                window_rect,
                pose.opacity,
                viewport_clip,
            )?;
        }

        // Emit scroll drag drop-zone preview immediately behind the grabbed window (and behind
        // any higher-z floating windows) so it sits cleanly above lower-z tiled windows.
        if !drop_preview_emitted
            && !item.outgoing
            && grabbed_id == Some(win_id)
            && let Some(preview_rect) = drop_preview_rect
        {
            elements.push(KylverRenderElement::Solid(SolidColorRenderElement::new(
                scene.drop_preview_id.clone(),
                preview_rect,
                CommitCounter::default(),
                drop_preview_color,
                Kind::Unspecified,
            )));
            drop_preview_emitted = true;
        }
    }

    if !drop_preview_emitted && let Some(preview_rect) = drop_preview_rect {
        elements.push(KylverRenderElement::Solid(SolidColorRenderElement::new(
            scene.drop_preview_id.clone(),
            preview_rect,
            CommitCounter::default(),
            drop_preview_color,
            Kind::Unspecified,
        )));
    }

    // 5g. Overview backdrop scrim behind all managed windows and above wallpaper / Background /
    // Bottom shell panels.
    if overview_active && !isolating_window {
        let out = state.core.output_size();
        let scrim_rect = Rectangle::<i32, Physical>::new(
            (0, 0).into(),
            (out.width.max(1), out.height.max(1)).into(),
        );
        elements.push(KylverRenderElement::Solid(SolidColorRenderElement::new(
            scene.overview_scrim_id.clone(),
            scrim_rect,
            CommitCounter::default(),
            OVERVIEW_SCRIM_COLOR,
            Kind::Unspecified,
        )));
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

        // 7. Compositor-native desktop wallpaper layer at the very bottom of the scene
        //    (behind `PanelLayer::Background`, all managed windows, and their drop shadows).
        let _ = scene.sync_wallpaper(state);
        for wp_elem in scene.wallpaper.render_elements(renderer) {
            elements.push(KylverRenderElement::Memory(wp_elem));
        }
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

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        os::unix::net::UnixStream,
        path::Path,
        sync::Arc,
        time::{Duration, Instant},
    };

    use kylver_core::{Action, Size, WindowId};
    use kylver_gpu::{
        DecorationRenderHost, DecorationSurfaceId, MemfdPanelHost, VulkanHostContext,
    };
    use kylver_protocol::{
        shm_ring::{INSTANCE_BYTE_SIZE, RingLayout, ShmRingWriter},
        wayland::client::{
            kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
            kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
        },
    };
    use kylver_tokens::ThemeStore;
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_registry, wl_surface},
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    use super::{
        SceneRenderState, sync_memfd_panels_with_renderer, sync_window_decorations_with_renderer,
    };
    use crate::state::{ClientState, KylverState};

    #[derive(Default)]
    struct TestWaylandClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        rune_manager: Option<KylverRuneSurfaceManagerV1>,
        frame_dones: Vec<(u32, u32)>,
        gpu_resets: usize,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for TestWaylandClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "kylver_rune_surface_manager_v1" => {
                        state.rune_manager = Some(registry.bind(name, 1, qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for TestWaylandClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_surface::WlSurface, ()> for TestWaylandClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for TestWaylandClient {
        fn event(
            _: &mut Self,
            wm_base: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for TestWaylandClient {
        fn event(
            _: &mut Self,
            xdg_surf: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surf.ack_configure(serial);
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for TestWaylandClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<KylverRuneSurfaceManagerV1, ()> for TestWaylandClient {
        fn event(
            state: &mut Self,
            _: &KylverRuneSurfaceManagerV1,
            event: kylver_rune_surface_manager_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let kylver_rune_surface_manager_v1::Event::GpuReset = event {
                state.gpu_resets += 1;
            }
        }
    }
    impl Dispatch<KylverRuneSurfaceV1, ()> for TestWaylandClient {
        fn event(
            state: &mut Self,
            _: &KylverRuneSurfaceV1,
            event: kylver_rune_surface_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let kylver_rune_surface_v1::Event::FrameDone {
                slot_idx,
                frame_seq,
            } = event
            {
                state.frame_dones.push((slot_idx, frame_seq));
            }
        }
    }

    fn pump_client(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &Connection,
        queue: &mut wayland_client::EventQueue<TestWaylandClient>,
        client: &mut TestWaylandClient,
    ) {
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    }

    fn step_16ms(state: &mut KylverState) -> bool {
        state.last_tick = Instant::now()
            .checked_sub(Duration::from_millis(16))
            .unwrap_or(state.last_tick);
        state.tick_animations()
    }

    #[test]
    fn sync_window_decorations_fast_path_skip_and_transient_nine_slice_routing() {
        let ctx = VulkanHostContext::new()
            .or_else(|_| VulkanHostContext::new_headless_fallback())
            .expect("init VulkanHostContext");
        let panel_host = MemfdPanelHost::new_offscreen(ctx);
        let mut deco_host =
            DecorationRenderHost::new_offscreen(panel_host.context()).expect("decoration host");
        let mut scene = SceneRenderState::new();

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-render-fastpath-test".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<TestWaylandClient>();
        let qh = queue.handle();
        let mut client = TestWaylandClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");

        // Map two real Wayland toplevels so `state.windows` and `state.core` are both populated.
        let s1 = compositor.create_surface(&qh, ());
        let x1 = wm_base.get_xdg_surface(&s1, &qh, ());
        let t1 = x1.get_toplevel(&qh, ());
        s1.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let s2 = compositor.create_surface(&qh, ());
        let x2 = wm_base.get_xdg_surface(&s2, &qh, ());
        let _t2 = x2.get_toplevel(&qh, ());
        s2.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let mut ids: Vec<WindowId> = state.windows.keys().copied().collect();
        ids.sort();
        assert_eq!(ids.len(), 2);
        let (w1, w2) = (ids[0], ids[1]);
        assert_eq!(state.core.focused_window(), Some(w2));

        // Settle initial spawn animations and run an initial decoration sync.
        for _ in 0..200 {
            if !step_16ms(&mut state) {
                break;
            }
        }
        assert!(!state.decorations_dirty);
        assert!(!state.ssd_engine.is_window_transitioning(w1, true));
        assert!(!state.ssd_engine.is_window_transitioning(w2, true));

        let _ = sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        );
        let (u1, o1) = scene.window_decoration_surface_ids(w1);
        assert!(
            matches!(u1, Some(DecorationSurfaceId::NineSlicePatch(_)))
                || matches!(o1, Some(DecorationSurfaceId::NineSlicePatch(_))),
            "settled window must use shared NineSlicePatch cache: underlay={u1:?}, overlay={o1:?}"
        );

        // 1. Cursor-only pointer motion frames inside the focused window MUST hit the O(1) skip
        //    with zero full syncs and zero GPU renders.
        let w2_rect = state.visual_pose(w2).expect("w2 pose").rect;
        let w2_cx = f64::from(w2_rect.x + w2_rect.width * 0.5);
        let w2_cy = f64::from(w2_rect.y + w2_rect.height * 0.5);
        let runs_settled = scene.deco_sync_full_runs;
        let renders_settled = deco_host.render_count();

        for i in 0..10 {
            let dx = f64::from(i) * 3.0;
            state.apply_pointer_motion((w2_cx + dx, w2_cy).into(), 100 + i * 8);
            assert!(!step_16ms(&mut state));
            let updated = sync_window_decorations_with_renderer(
                &mut state,
                &panel_host,
                &mut deco_host,
                &mut scene,
                None,
            );
            assert!(!updated, "cursor-only frame must return false");
        }
        let _ = state.apply_relative_pointer_motion((2.0, 1.0).into(), (2.0, 1.0).into(), 200, 200);
        assert!(!step_16ms(&mut state));
        assert!(!sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        ));
        assert_eq!(
            scene.deco_sync_full_runs, runs_settled,
            "cursor-only pointer motion frames must not execute full decoration sync"
        );
        assert_eq!(
            deco_host.render_count(),
            renders_settled,
            "cursor-only pointer motion frames must execute zero GPU renders"
        );

        // 2. Focus change while `decorations_dirty == true` (pre-tick sync) must NOT poison the
        //    skip cache, and once ticked, transitioning 9-slice passes route to `WindowNineSlice`
        //    without bloating the shared `NineSlicePatch` LRU cache.
        state.dispatch(Action::FocusWindow { id: w1 });
        assert!(state.decorations_dirty);
        let before_dirty_sync = scene.deco_sync_full_runs;
        let _ = sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        );
        assert_eq!(scene.deco_sync_full_runs, before_dirty_sync + 1);

        // Advance one 16ms frame so SSD focus spring starts transitioning.
        assert!(step_16ms(&mut state));
        assert!(!state.decorations_dirty);
        assert!(
            state.ssd_engine.is_window_transitioning(w1, true),
            "newly focused window must be mid-SSD transition"
        );
        let patch_count_before_transition = deco_host.patch_cache_len();
        let runs_before_transition = scene.deco_sync_full_runs;
        let _ = sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        );
        assert_eq!(
            scene.deco_sync_full_runs,
            runs_before_transition + 1,
            "decoration spring tick must invalidate fast-path skip"
        );
        let (u1_mid, o1_mid) = scene.window_decoration_surface_ids(w1);
        assert_eq!(
            u1_mid,
            Some(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 0,
            }),
            "transitioning 9-slice underlay must route to WindowNineSlice"
        );
        assert_eq!(
            o1_mid,
            Some(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 1,
            }),
            "transitioning 9-slice overlay must route to WindowNineSlice"
        );

        // Step several mid-transition frames: shared patch cache must not grow!
        for _ in 0..5 {
            if !state.ssd_engine.is_window_transitioning(w1, true) {
                break;
            }
            let _ = step_16ms(&mut state);
            if !state.ssd_engine.is_window_transitioning(w1, true) {
                break;
            }
            let _ = sync_window_decorations_with_renderer(
                &mut state,
                &panel_host,
                &mut deco_host,
                &mut scene,
                None,
            );
            assert_eq!(
                deco_host.patch_cache_len(),
                patch_count_before_transition,
                "mid-transition 9-slice frames must not pollute shared NineSlicePatch LRU"
            );
        }

        // Step until the SSD spring settles and verify the exact settle tick re-runs sync and
        // switches back to shared `NineSlicePatch` while keeping `WindowNineSlice` backings warm!
        let mut saw_settle = false;
        for _ in 0..240 {
            let was_trans = state.ssd_engine.is_window_transitioning(w1, true);
            let _ = step_16ms(&mut state);
            if was_trans && !state.ssd_engine.is_window_transitioning(w1, true) {
                let runs_before_settle = scene.deco_sync_full_runs;
                let _ = sync_window_decorations_with_renderer(
                    &mut state,
                    &panel_host,
                    &mut deco_host,
                    &mut scene,
                    None,
                );
                assert_eq!(
                    scene.deco_sync_full_runs,
                    runs_before_settle + 1,
                    "settle tick must trigger sync to swap back to NineSlicePatch"
                );
                saw_settle = true;
                break;
            }
        }
        assert!(saw_settle, "SSD focus spring must settle within 240 frames");

        let (u1_settled, o1_settled) = scene.window_decoration_surface_ids(w1);
        assert!(
            matches!(u1_settled, Some(DecorationSurfaceId::NineSlicePatch(_))),
            "settled underlay must switch back to shared NineSlicePatch, got {u1_settled:?}"
        );
        assert!(
            matches!(o1_settled, Some(DecorationSurfaceId::NineSlicePatch(_))),
            "settled overlay must switch back to shared NineSlicePatch, got {o1_settled:?}"
        );
        assert!(
            scene.has_decoration_backing(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 0,
            }) && scene.has_decoration_backing(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 1,
            }),
            "warm WindowNineSlice backings must remain retained until window closes"
        );

        // Once settled, subsequent idle frames hit the O(1) fast-path skip again.
        let runs_after_focus_settle = scene.deco_sync_full_runs;
        assert!(!sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        ));
        assert_eq!(scene.deco_sync_full_runs, runs_after_focus_settle);

        // 3. Window metadata change invalidates the fast-path skip.
        state.dispatch(Action::WindowMetadataChanged {
            id: w1,
            app_id: "com.example.editor".to_owned(),
            title: "Editor".to_owned(),
        });
        let _ = step_16ms(&mut state);
        let runs_before_meta = scene.deco_sync_full_runs;
        let _ = sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        );
        assert_eq!(
            scene.deco_sync_full_runs,
            runs_before_meta + 1,
            "WindowMetadataChanged must invalidate sync_window_decorations skip cache"
        );

        // 4. Theme reload / roundness change invalidates the fast-path skip.
        let _ = state.set_theme_roundness(150);
        let _ = step_16ms(&mut state);
        let runs_before_theme = scene.deco_sync_full_runs;
        let _ = sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        );
        assert_eq!(
            scene.deco_sync_full_runs,
            runs_before_theme + 1,
            "theme roundness reload must invalidate sync_window_decorations skip cache"
        );

        // 4b. Toggling floating state while overview is active bumps `metadata_revision`,
        //     invalidates the fast-path skip even after `decorations_dirty` clears, and re-syncs
        //     the overview window label with the `"Float"` badge.
        state.dispatch(Action::OpenOverview);
        for _ in 0..240 {
            if !step_16ms(&mut state) {
                break;
            }
        }
        assert!(state.core.is_overview_active());
        assert!(!state.decorations_dirty);
        let _ = sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        );
        assert!(
            scene.has_decoration_backing(DecorationSurfaceId::WindowLabel { window_id: w1 }),
            "overview mode must render WindowLabel backing for w1"
        );
        assert_eq!(state.overview_badge_for_window(w1), None);

        let meta_rev_before_float = state.metadata_revision();
        let runs_before_float = scene.deco_sync_full_runs;
        let renders_before_float = deco_host.render_count();
        state.dispatch(Action::ToggleFloating { id: w1 });
        assert_ne!(
            state.metadata_revision(),
            meta_rev_before_float,
            "ToggleFloating must bump metadata_revision"
        );
        assert_eq!(
            state.overview_badge_for_window(w1).as_deref(),
            Some("Float")
        );
        let _ = step_16ms(&mut state);
        assert!(!state.decorations_dirty);
        let updated = sync_window_decorations_with_renderer(
            &mut state,
            &panel_host,
            &mut deco_host,
            &mut scene,
            None,
        );
        assert!(
            updated,
            "toggling floating state in overview must re-render the WindowLabel with Float badge"
        );
        assert_eq!(
            scene.deco_sync_full_runs,
            runs_before_float + 1,
            "ToggleFloating in overview must invalidate sync_window_decorations skip cache"
        );
        assert!(
            deco_host.render_count() > renders_before_float,
            "overview label with newly added Float badge must execute a fresh GPU render"
        );

        // 5. Closing `w1` prunes its `WindowNineSlice` backings via both `prune_closed` and
        //    `sync_window_decorations`.
        let only_w2: HashSet<WindowId> = [w2].into_iter().collect();
        scene.prune_closed(&only_w2);
        assert!(
            !scene.has_decoration_backing(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 0,
            }),
            "prune_closed must release WindowNineSlice backing for closed window"
        );
        assert!(
            !scene.has_decoration_backing(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 1,
            }),
            "prune_closed must release WindowNineSlice overlay backing for closed window"
        );
        t1.destroy();
        x1.destroy();
        s1.destroy();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.windows.contains_key(&w1));
    }

    #[test]
    fn sync_memfd_panels_renders_rune_surface_backing_and_cleans_up() {
        let ctx = VulkanHostContext::new()
            .or_else(|_| VulkanHostContext::new_headless_fallback())
            .expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_offscreen(ctx);
        let mut scene = SceneRenderState::new();

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-rune-surface-sync-test".to_owned(),
            Size::new(1280, 720),
            true,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<TestWaylandClient>();
        let qh = queue.handle();
        let mut client = TestWaylandClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let rune_mgr = client
            .rune_manager
            .clone()
            .expect("kylver_rune_surface_manager_v1");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        let rune_surface = rune_mgr.attach_surface(&surface, &qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let layout = RingLayout::new(16, 64, 32).expect("valid layout");
        let writer = ShmRingWriter::create("sync-test-ring", layout).expect("create ring");
        rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());

        let instances = vec![0_u8; INSTANCE_BYTE_SIZE];
        let count = writer
            .write_slot_instances(0, &instances)
            .expect("write slot 0");
        assert_eq!(count, 1);
        rune_surface.commit_frame(0, 1, 1, 0, 0, 64, 32, 320, 200, 0, 255, 1);
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(state.rune_surfaces.has_pending_commits());
        assert!(state.rune_surfaces.any_wants_next_frame());
        assert!(
            client.frame_dones.is_empty(),
            "GPU-backed mode must defer frame_done until sync + flush"
        );

        let panel_id = state
            .rune_surfaces
            .surfaces()
            .next()
            .expect("rune surface record")
            .id;

        let updated =
            sync_memfd_panels_with_renderer(&mut state, &mut panel_host, &mut scene, None);
        assert!(updated, "sync_memfd_panels must ingest rune surface commit");
        assert!(
            !state.rune_surfaces.has_pending_commits(),
            "pending commit must be consumed"
        );
        assert!(
            scene.has_shell_panel_backing(panel_id),
            "scene must hold rendered backing for rune surface"
        );
        let host_surf = panel_host
            .panel(panel_id)
            .expect("registered on MemfdPanelHost");
        assert_eq!(host_surf.width(), 320);
        assert_eq!(host_surf.height(), 200);
        assert!(state.rune_surfaces.has_pending_frame_dones());

        state.rune_surfaces.flush_frame_dones();
        state.rune_surfaces.send_gpu_reset();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.frame_dones, vec![(0, 1)]);
        assert_eq!(client.gpu_resets, 1);

        // Destroying wl_surface BEFORE kylver_rune_surface_v1 immediately clears
        // `any_wants_next_frame()` and prunes both MemfdPanelHost and SceneRenderState backings.
        toplevel.destroy();
        xdg_surface.destroy();
        surface.destroy();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            !state.rune_surfaces.any_wants_next_frame(),
            "dead wl_surface must not keep any_wants_next_frame active"
        );

        let pruned = sync_memfd_panels_with_renderer(&mut state, &mut panel_host, &mut scene, None);
        assert!(
            pruned,
            "sync_memfd_panels must prune rune surface whose wl_surface died"
        );
        assert!(panel_host.panel(panel_id).is_none());
        assert!(!scene.has_shell_panel_backing(panel_id));

        // Destroying the orphaned kylver_rune_surface_v1 afterwards is a clean no-op.
        rune_surface.destroy();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.rune_surfaces.is_empty());
    }
}
