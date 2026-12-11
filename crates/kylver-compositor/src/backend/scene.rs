//! Unified Stage B single-pass Vulkan/`wgpu` scene host, buffer synchronization, frosted-glass
//! backdrop blur scheduling, in-compositor Rune SSD integration, and Direct Scanout evaluation.
//!
//! [`StageBSceneHost`] owns all per-output Stage B GPU caches and pipelines ([`SceneCompositor`],
//! [`BackdropBlurPipeline`], [`DmabufImportCache`], [`ShmTextureCache`],
//! [`SinglePixelTextureCache`], [`AsyncCaptureReadback`], [`SsdSceneBuilder`],
//! [`SsdHoverState`], and [`DirectScanoutStats`]) and encodes an entire compositor frame (dirty
//! `kylver-shell` panels, in-compositor `kylver-ssd` chrome, client surfaces, resize crossfades,
//! scissor-clipped frosted-glass backdrop blur, drop shadows, overlays, and cursor) into a single
//! `wgpu::Queue::submit` batch.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use kylver_core::{Anchor, DecorationStyle, Rect, Size, WindowId, WindowPose};
use kylver_gpu::{
    AsyncCaptureReadback, BackdropBlurPipeline, BackdropBlurRegion, BlurPassStats, CaptureCropRect,
    CapturePixelFormat, CaptureReadbackResult, CaptureSlotTicket, ClientBufferId, ClientDmabufDesc,
    DirectScanoutDecision, DirectScanoutStats, DmabufImportCache, DmabufPlaneDesc,
    ExternalTextureRef, GpuError, ImportedClientTexture, MAX_DMABUF_PLANES, MemfdPanelHost,
    OutputScanoutCaps, OutputTransform, OverlayBlocker, OverlayBlockerKind, PanelId,
    ScanoutCandidateSurface, SceneCompositor, SceneCompositorStats, SceneFrame, SceneItem,
    SceneLoadOp, SceneQuad, SceneQuadFlags, SceneResources, SceneTextureKey, ShmPixelFormat,
    ShmTextureCache, SinglePixelTextureCache, SsdDrawItem, VulkanHostContext,
    encode_foreign_queue_acquire, encode_foreign_queue_release, evaluate_direct_scanout,
};
use kylver_protocol::{
    shm_ring::PanelGlassSpec,
    wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};
use kylver_ssd::{SsdMetrics, SsdNegotiationPolicy, SsdSceneBuilder, SsdWindowSpec};
use kylver_tokens::{Rgba, SemanticTokens};
use rune::render::Instance;
use smithay::{
    backend::{
        allocator::Buffer as AllocatorBuffer,
        renderer::utils::{CommitCounter, with_renderer_surface_state},
    },
    desktop::PopupManager,
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::{
        Resource,
        backend::ObjectId,
        protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface},
    },
    utils::{IsAlive, Logical, Point, Transform},
    wayland::{
        compositor::{
            BufferAssignment, SubsurfaceCachedState, SurfaceAttributes, TraversalAction,
            with_states, with_surface_tree_downward,
        },
        dmabuf::get_dmabuf,
        shm::with_buffer_contents,
        single_pixel_buffer::get_single_pixel_buffer,
    },
};
use tracing::{debug, trace, warn};

use crate::{
    backend::render::{CURSOR_HEIGHT, CURSOR_WIDTH, crossfade_old_alpha, default_cursor_rgba},
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    shell_protocol::ShellPanelRecord,
    ssd_input::{SsdHoverState, build_ssd_window_spec_with_policy},
    state::{KylverState, window_geometry_offset},
    xwayland::ManagedWindow,
};

/// Duration of the Niri-style ease-out crossfade when a client commits a newly resized frame.
pub const RESIZE_CROSSFADE_DURATION: Duration = Duration::from_millis(120);

/// Reserved [`ClientBufferId`] for the software pointer arrow uploaded once into
/// [`ShmTextureCache`]. Client buffer IDs start at `1` so this sentinel never collides.
const SOFTWARE_CURSOR_BUFFER_ID: ClientBufferId = ClientBufferId(u64::MAX);

/// External texture ID reserved for the intermediate backdrop-blur render target when the output
/// target texture lacks [`wgpu::TextureUsages::TEXTURE_BINDING`].
const INTERMEDIATE_SCENE_VIEW_ID: u64 = 1;

/// Filtering options controlling which elements are rendered in a Stage B frame pass (live display
/// presentation vs capture-filtered screenshot/recording/screencopy passes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageBRenderOptions {
    /// Whether the pointer cursor (client cursor surface or software arrow sprite) should be drawn.
    pub include_cursor: bool,
    /// When `true`, omits `capture-overlay` and `capture-hud` shell panels so screenshots and
    /// recordings never capture their own chrome.
    pub exclude_capture_ui: bool,
    /// When `Some(id)`, isolates rendering to the specified window (and its popups) without shell
    /// panels or other overlapping windows.
    pub only_window: Option<WindowId>,
}

impl StageBRenderOptions {
    /// Default options for live display presentation (`include_cursor = true`, no filtering).
    #[must_use]
    pub const fn display() -> Self {
        Self {
            include_cursor: true,
            exclude_capture_ui: false,
            only_window: None,
        }
    }
}

impl Default for StageBRenderOptions {
    fn default() -> Self {
        Self::display()
    }
}

/// Per-frame telemetry returned by [`StageBSceneHost::render_frame_into_view`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StageBFrameReport {
    /// Number of dirty out-of-process `kylver-shell` panels rasterized in this frame.
    pub dirty_panels_encoded: usize,
    /// Number of [`SceneCompositor::encode_pass`] render passes encoded into the command encoder.
    pub scene_passes_encoded: usize,
    /// Cumulative frosted-glass backdrop blur and drop-shadow statistics for this frame.
    pub blur_stats: BlurPassStats,
    /// Scene compositor draw and cache statistics for this frame.
    pub compositor_stats: SceneCompositorStats,
    /// Number of active client DMA-BUF textures bracketed by foreign-queue barriers.
    pub active_dmabuf_count: usize,
    /// Whether an intermediate texture was used because the output target lacked
    /// [`wgpu::TextureUsages::TEXTURE_BINDING`].
    pub used_intermediate_blur_target: bool,
}

/// Resolved GPU texture metadata for a single committed Wayland surface after
/// [`StageBSceneHost::sync_surface_buffers`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedSurfaceBuffer {
    /// Texture lookup key in [`SceneCompositor`]'s caches.
    pub texture_key: SceneTextureKey,
    /// Stable compositor buffer ID (for cache eviction and scanout lookup).
    pub buffer_id: ClientBufferId,
    /// Backing buffer dimensions in buffer pixels.
    pub buffer_size: (u32, u32),
    /// Logical surface destination dimensions (`wp_viewport` or `buffer_size / buffer_scale`).
    pub surface_size: (i32, i32),
    /// Normalized `[0.0, 1.0]` UV source rectangle (honoring `wp_viewport::set_source`).
    pub src_uv: Rect,
    /// Surface commit counter captured when inspecting `RendererSurfaceState`.
    pub commit: CommitCounter,
    /// Whether this surface is backed by a zero-copy imported Linux DMA-BUF.
    pub is_dmabuf: bool,
    /// DRM `(fourcc, modifier)` format pair when `is_dmabuf` is `true`.
    pub dmabuf_format: Option<(u32, u64)>,
    /// Buffer orientation transform reported by the Wayland surface.
    pub buffer_transform: OutputTransform,
    /// Whether the surface is fully opaque (opaque pixel format or full-surface opaque region).
    pub is_opaque: bool,
}

/// Snapshot of synchronized client surface textures produced by
/// [`StageBSceneHost::sync_surface_buffers`].
#[derive(Debug, Default)]
pub struct SyncedSurfaceBuffers {
    /// Map from `wl_surface` [`ObjectId`] to its resolved GPU texture metadata.
    pub surfaces: HashMap<ObjectId, ResolvedSurfaceBuffer>,
    /// Deduplicated list of active DMA-BUF [`ClientBufferId`]s referenced this frame for
    /// foreign-queue acquire/release barriers.
    pub active_dmabuf_ids: Vec<ClientBufferId>,
}

impl SyncedSurfaceBuffers {
    /// Looks up the resolved buffer metadata for `surface`, if synchronized.
    #[must_use]
    pub fn get(&self, surface: &WlSurface) -> Option<&ResolvedSurfaceBuffer> {
        self.surfaces.get(&surface.id())
    }
}

struct PooledRenderTarget {
    // Field order is load-bearing: `view` MUST drop before `texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    generation: u64,
}

impl PooledRenderTarget {
    fn new(
        device: &wgpu::Device,
        label: &'static str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        generation: u64,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            texture,
            width,
            height,
            format,
            generation,
        }
    }

    fn matches(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width && self.height == height && self.format == format
    }
}

#[derive(Debug, Clone, Copy)]
struct StageBWindowSnapshot {
    commit: CommitCounter,
    committed_size: Size,
    texture_key: SceneTextureKey,
    surface_size: (i32, i32),
    src_uv: Rect,
    geo_offset: Point<i32, Logical>,
}

#[derive(Debug, Clone, Copy)]
struct StageBResizeCrossfade {
    old_texture_key: SceneTextureKey,
    old_surface_size: (i32, i32),
    old_src_uv: Rect,
    old_geo_offset: Point<i32, Logical>,
    started_at: Instant,
    duration: Duration,
}

#[derive(Debug, Clone, Copy)]
struct ActiveCrossfadeDraw {
    texture_key: SceneTextureKey,
    surface_size: (i32, i32),
    src_uv: Rect,
    geo_offset: Point<i32, Logical>,
    alpha: f32,
}

#[derive(Debug, Clone, Copy)]
struct PendingSsdDraw {
    window_id: WindowId,
    pose: WindowPose,
    start: usize,
    end: usize,
}

/// Unified Stage B GPU scene host owning all per-output compositing, blur, client import, SSD,
/// capture readback, and Direct Scanout state.
pub struct StageBSceneHost {
    /// Single-pass `wgpu` scene compositor with dynamic uniform slab and bind-group cache.
    pub compositor: SceneCompositor,
    /// Lazily allocated scissor-clipped frosted-glass backdrop blur & analytical drop shadow pass.
    pub backdrop_blur: BackdropBlurPipeline,
    /// Zero-copy imported client DMA-BUF texture cache.
    pub dmabuf_cache: DmabufImportCache,
    /// Uploaded `wl_shm` CPU-backed client texture cache (plus software pointer cursor sprite).
    pub shm_cache: ShmTextureCache,
    /// Bounded 1×1 texture cache for `wp_single_pixel_buffer_v1` surfaces.
    pub single_pixel_cache: SinglePixelTextureCache,
    /// Pooled double-buffered async/sync offscreen capture readback ring.
    pub capture_readback: AsyncCaptureReadback,
    /// CPU-only Rune Server-Side Decoration (SSD) layout engine & per-window instance cache.
    pub ssd_builder: SsdSceneBuilder,
    /// Pointer hover state over SSD chrome zones (drives hover highlights and cursor feedback).
    pub ssd_hover: SsdHoverState,
    /// Per-output Direct Scanout decision telemetry.
    pub scanout_stats: DirectScanoutStats,

    ssd_negotiation: SsdNegotiationPolicy,
    buffer_ids: HashMap<ObjectId, ClientBufferId>,
    next_buffer_id: u64,
    shm_commits: HashMap<ObjectId, CommitCounter>,
    window_snapshots: HashMap<WindowId, StageBWindowSnapshot>,
    crossfades: HashMap<WindowId, StageBResizeCrossfade>,
    cursor_uploaded: bool,
    intermediate_target: Option<PooledRenderTarget>,
    capture_target: Option<PooledRenderTarget>,
    next_target_generation: u64,
    ssd_instance_scratch: Vec<Instance>,
}

impl StageBSceneHost {
    /// Creates a new [`StageBSceneHost`] backed by the shared [`VulkanHostContext`] device.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        let compositor = SceneCompositor::new(ctx)?;
        Ok(Self {
            compositor,
            backdrop_blur: BackdropBlurPipeline::new(),
            dmabuf_cache: DmabufImportCache::new(),
            shm_cache: ShmTextureCache::new(),
            single_pixel_cache: SinglePixelTextureCache::new(),
            capture_readback: AsyncCaptureReadback::new(),
            ssd_builder: SsdSceneBuilder::new(),
            ssd_hover: SsdHoverState::new(),
            scanout_stats: DirectScanoutStats::new(),
            ssd_negotiation: SsdNegotiationPolicy::default(),
            buffer_ids: HashMap::new(),
            next_buffer_id: 1,
            shm_commits: HashMap::new(),
            window_snapshots: HashMap::new(),
            crossfades: HashMap::new(),
            cursor_uploaded: false,
            intermediate_target: None,
            capture_target: None,
            next_target_generation: 1,
            ssd_instance_scratch: Vec::new(),
        })
    }

    /// Returns the active [`SsdNegotiationPolicy`] used for CSD/SSD decoration resolution.
    #[must_use]
    pub const fn ssd_negotiation(&self) -> SsdNegotiationPolicy {
        self.ssd_negotiation
    }

    /// Updates the [`SsdNegotiationPolicy`] used when building window decorations.
    pub fn set_ssd_negotiation(&mut self, policy: SsdNegotiationPolicy) {
        self.ssd_negotiation = policy;
    }

    /// Returns `true` while any window has an in-flight zero-copy resize texture crossfade.
    #[must_use]
    pub fn has_active_crossfades(&self) -> bool {
        !self.crossfades.is_empty()
    }

    /// Looks up the compositor-assigned [`ClientBufferId`] for a Wayland `wl_buffer` [`ObjectId`].
    #[must_use]
    pub fn lookup_client_buffer_id(&self, buffer_object_id: &ObjectId) -> Option<ClientBufferId> {
        self.buffer_ids.get(buffer_object_id).copied()
    }

    /// Evicts a destroyed Wayland `wl_buffer` by its [`ObjectId`], reclaiming its GPU texture and
    /// compositor bind group immediately. Returns the evicted [`ClientBufferId`], if tracked.
    pub fn evict_wayland_buffer(&mut self, buffer_object_id: &ObjectId) -> Option<ClientBufferId> {
        let id = self.buffer_ids.remove(buffer_object_id)?;
        self.evict_client_buffers(&[id]);
        Some(id)
    }

    /// Evicts the specified [`ClientBufferId`]s from [`DmabufImportCache`], [`ShmTextureCache`],
    /// and [`SceneCompositor`]'s bind-group cache, dropping any crossfade referencing them.
    pub fn evict_client_buffers(&mut self, ids: &[ClientBufferId]) {
        if ids.is_empty() {
            return;
        }
        let id_set: HashSet<ClientBufferId> = ids.iter().copied().collect();
        for &id in ids {
            let _ = self.dmabuf_cache.evict(id);
            let _ = self.shm_cache.evict(id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ClientBuffer(id));
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ShmBuffer(id));
        }
        self.buffer_ids.retain(|_, cid| !id_set.contains(cid));
        self.crossfades
            .retain(|_, fade| match fade.old_texture_key {
                SceneTextureKey::ClientBuffer(id) | SceneTextureKey::ShmBuffer(id) => {
                    !id_set.contains(&id)
                }
                _ => true,
            });
        self.window_snapshots
            .retain(|_, snap| match snap.texture_key {
                SceneTextureKey::ClientBuffer(id) | SceneTextureKey::ShmBuffer(id) => {
                    !id_set.contains(&id)
                }
                _ => true,
            });
    }

    /// Synchronizes committed Wayland client buffers (DMA-BUF, `wl_shm`, and
    /// `wp_single_pixel_buffer_v1`) across all live managed windows, subsurfaces, `xdg_popup`s,
    /// XWayland override-redirect windows, drag-and-drop icons, and client cursor surfaces.
    ///
    /// Returns a [`SyncedSurfaceBuffers`] map of resolved [`SceneTextureKey`]s plus the
    /// deduplicated list of active DMA-BUF [`ClientBufferId`]s requiring Vulkan foreign-queue
    /// acquire/release barriers around the scene pass.
    pub fn sync_surface_buffers(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
    ) -> SyncedSurfaceBuffers {
        let mut synced = SyncedSurfaceBuffers::default();
        let mut active_dmabuf_set: HashSet<ClientBufferId> = HashSet::new();
        let mut visited_surfaces: HashSet<ObjectId> = HashSet::new();

        let mut root_surfaces: Vec<WlSurface> = Vec::new();

        for win in state.core.windows_back_to_front() {
            if let Some(managed) = state.windows.get(&win.id) {
                if let Some(surface) = managed.wl_surface() {
                    root_surfaces.push(surface);
                }
                if let ManagedWindow::Wayland(toplevel) = managed {
                    for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                        root_surfaces.push(popup.wl_surface().clone());
                    }
                }
            }
        }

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

        // Expand every root surface into its full subsurface tree and sync each unique surface.
        let mut all_surfaces: Vec<WlSurface> = Vec::new();
        for root in root_surfaces {
            with_surface_tree_downward(
                &root,
                (),
                |_, _, ()| TraversalAction::DoChildren(()),
                |surf, _, ()| {
                    if visited_surfaces.insert(surf.id()) {
                        all_surfaces.push(surf.clone());
                    }
                },
                |_, _, ()| true,
            );
        }

        for surface in &all_surfaces {
            if let Some(resolved) = self.sync_single_surface(ctx, surface) {
                if resolved.is_dmabuf && active_dmabuf_set.insert(resolved.buffer_id) {
                    synced.active_dmabuf_ids.push(resolved.buffer_id);
                }
                synced.surfaces.insert(surface.id(), resolved);
            }
        }

        // Prune SHM commit tracking for dead surfaces.
        self.shm_commits
            .retain(|id, _| visited_surfaces.contains(id));

        synced
    }

    /// Evaluates whether the active output can engage zero-copy Direct Scanout on this frame,
    /// updating [`Self::scanout_stats`] with the resulting [`DirectScanoutDecision`].
    pub fn evaluate_output_scanout(
        &mut self,
        state: &KylverState,
        caps: &OutputScanoutCaps,
    ) -> DirectScanoutDecision {
        let mut candidates = Vec::new();
        let mut blockers = Vec::new();

        let has_fullscreen = state.core.has_active_fullscreen();

        // 1. Capture & global interactive drag/crossfade blockers.
        if state.capture.has_work_due() || state.capture.is_recording() {
            blockers.push(OverlayBlocker {
                kind: OverlayBlockerKind::CaptureInProgress,
                rect: caps.output_rect(),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }

        if state.core.active_grab().is_some() || self.has_active_crossfades() {
            blockers.push(OverlayBlocker {
                kind: OverlayBlockerKind::ActiveDragOrCrossfade,
                rect: Rect::default(),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }

        // 2. Obstructing visible shell panels (layers above managed windows).
        for panel in state.shell.visible_panels_front_to_back() {
            let hidden_by_fullscreen =
                has_fullscreen && matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top);
            let behind_windows = matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom);
            if hidden_by_fullscreen || behind_windows {
                continue;
            }
            let kind = match panel.panel_key.as_str() {
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY => {
                    OverlayBlockerKind::CaptureOverlay
                }
                _ => match panel.role {
                    PanelRole::Notification => OverlayBlockerKind::NotificationToast,
                    PanelRole::Hud => OverlayBlockerKind::HudOrOsd,
                    PanelRole::Modal => OverlayBlockerKind::BackdropScrim,
                    _ => OverlayBlockerKind::ShellPanel,
                },
            };
            blockers.push(OverlayBlocker {
                kind,
                rect: panel_geometry_rect(panel),
                visible: panel.visible,
                blur_px: panel.last_glass.blur_px,
                opacity_u8: panel.last_glass.opacity_u8,
            });
        }

        // 3. Alive X11 override-redirect windows (menus/tooltips above fullscreen windows).
        for or_win in &state.override_redirect_windows {
            if !or_win.alive() {
                continue;
            }
            let geo = or_win.geometry();
            if geo.size.w > 0 && geo.size.h > 0 {
                blockers.push(OverlayBlocker {
                    kind: OverlayBlockerKind::ShellPanel,
                    rect: Rect::new(
                        geo.loc.x as f32,
                        geo.loc.y as f32,
                        geo.size.w as f32,
                        geo.size.h as f32,
                    ),
                    visible: true,
                    blur_px: 0,
                    opacity_u8: u8::MAX,
                });
            }
        }

        // 4. Software cursor blocker when no hardware cursor plane is available.
        let force_default_cursor = state.shell.has_visible_overlay_or_launcher();
        let cursor_hidden = !force_default_cursor
            && (state.is_pointer_locked()
                || matches!(state.cursor_status, CursorImageStatus::Hidden));
        if !cursor_hidden {
            blockers.push(OverlayBlocker {
                kind: OverlayBlockerKind::SoftwareCursor,
                rect: Rect::new(
                    state.pointer_location.x as f32,
                    state.pointer_location.y as f32,
                    CURSOR_WIDTH as f32,
                    CURSOR_HEIGHT as f32,
                ),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }

        // 5. Managed client window candidates in back-to-front stacking order.
        let mut ordered: Vec<(WindowId, WindowPose)> = state
            .core
            .windows_back_to_front()
            .into_iter()
            .map(|win| {
                let pose = state.visual_pose(win.id).unwrap_or(win.desired_pose);
                (win.id, pose)
            })
            .collect();
        ordered.sort_by_key(|(id, pose)| (pose.z_index, *id));

        for (win_id, pose) in ordered {
            let Some(managed) = state.windows.get(&win_id) else {
                continue;
            };
            let Some(wl_surface) = managed.wl_surface() else {
                continue;
            };

            let Some(info) = inspect_surface_scanout_info(&wl_surface) else {
                continue;
            };

            let buffer_id = self.get_or_assign_buffer_id(&info.buffer_object_id).0;
            let ssd_spec =
                build_ssd_window_spec_with_policy(state, win_id, None, self.ssd_negotiation);
            let has_ssd = ssd_spec.is_some_and(|spec| spec.style != DecorationStyle::None);

            let has_popups = match managed {
                ManagedWindow::Wayland(toplevel) => {
                    PopupManager::popups_for_surface(toplevel.wl_surface())
                        .next()
                        .is_some()
                }
                ManagedWindow::X11(_) => false,
            };
            let has_subsurfaces = surface_has_subsurfaces(&wl_surface);

            let has_animation = self.crossfades.contains_key(&win_id)
                || state.core.grabbed_window() == Some(win_id)
                || state.core.window(win_id).is_some_and(|w| {
                    let dp = w.desired_pose;
                    (dp.rect.x - pose.rect.x).abs() > 0.5
                        || (dp.rect.y - pose.rect.y).abs() > 0.5
                        || (dp.rect.width - pose.rect.width).abs() > 0.5
                        || (dp.rect.height - pose.rect.height).abs() > 0.5
                });

            let scale = caps.scale.max(0.05);
            let phys_rect = Rect::new(
                pose.rect.x * scale,
                pose.rect.y * scale,
                pose.rect.width * scale,
                pose.rect.height * scale,
            );

            candidates.push(ScanoutCandidateSurface {
                window_id: win_id,
                buffer_id,
                rect: phys_rect,
                scale: pose.scale,
                rotation: pose.rotation,
                opacity: pose.opacity,
                is_opaque: info.is_opaque,
                fourcc: info.fourcc,
                modifier: info.modifier,
                buffer_transform: info.buffer_transform,
                has_ssd,
                has_subsurfaces_or_popups: has_popups || has_subsurfaces,
                has_active_animation_or_crossfade: has_animation,
                requires_explicit_sync: false,
            });
        }

        let decision = evaluate_direct_scanout(caps, &candidates, &blockers);
        self.scanout_stats.record(decision);
        decision
    }

    /// Encodes and submits a complete Stage B compositor frame into `target_view` in **one**
    /// `wgpu::Queue::submit` batch (`[acquire_cmd?, scene_and_blur_cmd, release_cmd?]`).
    ///
    /// Includes:
    /// 1. Synchronizing queued `kylver-shell` panel commits and encoding dirty Rune panel passes
    ///    into the shared `CommandEncoder`.
    /// 2. Base scene composite (theme `surface.base` clear, back-to-front windows with full 2D
    ///    [`WindowPose`], concentric SDF corner clipping, grow-pad strips, zero-copy resize
    ///    crossfades, in-compositor `kylver-ssd` chrome, popups, and X11 override-redirect
    ///    windows).
    /// 3. Scissor-clipped frosted-glass backdrop blur and drop shadows for visible shell panels
    ///    (automatically routing through a pooled intermediate texture when `target_texture` lacks
    ///    [`wgpu::TextureUsages::TEXTURE_BINDING`], such as a `wgpu::SurfaceTexture`).
    /// 4. Software/client pointer cursor and foreign-queue DMA-BUF acquire/release barriers.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
    #[expect(
        clippy::too_many_arguments,
        reason = "matches the Stage B single-pass presentation contract threading state, panel host, target view/texture/format, size, and options"
    )]
    pub fn render_frame_into_view(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        options: StageBRenderOptions,
    ) -> Result<StageBFrameReport, GpuError> {
        if panel_host.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (out_w, out_h) = output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        let now = Instant::now();
        let theme_snapshot = state.theme_store.snapshot();
        let tokens = theme_snapshot.tokens.clone().normalized();
        let theme_revision = theme_snapshot.revision;

        self.compositor.begin_frame();
        self.backdrop_blur.begin_frame();

        // Ensure software cursor sprite is uploaded once into `ShmTextureCache`.
        if options.include_cursor {
            self.ensure_software_cursor_uploaded(panel_host.context())?;
        }

        // Prune closed windows from snapshots, crossfades, SSD builder, and compositor SSD cache.
        let live_ids: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
        self.prune_closed_windows(&live_ids);

        // 1. Sync pending `kylver-shell` panel registrations, resizes, rings, and commits, then
        //    encode dirty Rune panels directly into the shared CommandEncoder before borrowing
        //    `panel_host` immutably for scene compositing.
        self.sync_shell_panels_to_host(state, panel_host)?;

        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-stage-b-frame-encoder"),
                });
        let dirty_panels_encoded = panel_host.encode_dirty_panels(&mut encoder)?;

        // From here onward `panel_host` is strictly immutable, allowing simultaneous borrows of
        // `ctx = panel_host.context()` and `panels: Some(&*panel_host)`.
        let panel_host_ref: &MemfdPanelHost = &*panel_host;
        let ctx = panel_host_ref.context();

        // 2. Sync live client buffers (DMA-BUF, wl_shm, single-pixel).
        let mut synced = self.sync_surface_buffers(ctx, state);

        // Update zero-copy resize crossfade snapshots for all active-workspace windows.
        self.update_window_snapshots(state, &synced, now);

        // Keep any DMA-BUF texture referenced by an active crossfade in the barrier list.
        let mut active_dmabuf_set: HashSet<ClientBufferId> =
            synced.active_dmabuf_ids.iter().copied().collect();
        for fade in self.crossfades.values() {
            if let SceneTextureKey::ClientBuffer(id) = fade.old_texture_key
                && active_dmabuf_set.insert(id)
            {
                synced.active_dmabuf_ids.push(id);
            }
        }

        // 3. Collect ordered managed windows (back-to-front) and pre-sync Rune SSD instances into
        //    our reusable scratch buffer so `self.ssd_builder.atlas_mut()` can be borrowed freely
        //    during `SceneCompositor::encode_pass`.
        let mut ordered_windows: Vec<(WindowId, WindowPose, Size, bool)> = state
            .core
            .windows_back_to_front()
            .into_iter()
            .filter(|win| options.only_window.is_none_or(|target| win.id == target))
            .map(|win| {
                let pose = state.visual_pose(win.id).unwrap_or(win.desired_pose);
                (win.id, pose, win.committed_size, win.fullscreen)
            })
            .collect();
        ordered_windows.sort_by_key(|(id, pose, _, _)| (pose.z_index, *id));

        self.ssd_instance_scratch.clear();
        let mut window_ssd_specs: HashMap<WindowId, (SsdWindowSpec, Option<PendingSsdDraw>)> =
            HashMap::with_capacity(ordered_windows.len());
        for &(win_id, pose, _, _) in &ordered_windows {
            let hovered = self.ssd_hover.hovered_zone_for(win_id);
            let Some(spec) =
                build_ssd_window_spec_with_policy(state, win_id, hovered, self.ssd_negotiation)
            else {
                continue;
            };
            let pending_draw = if spec.style != DecorationStyle::None {
                let instances = self.ssd_builder.sync_window(&spec, &tokens, theme_revision);
                if instances.is_empty() {
                    None
                } else {
                    let start = self.ssd_instance_scratch.len();
                    self.ssd_instance_scratch.extend_from_slice(instances);
                    let end = self.ssd_instance_scratch.len();
                    Some(PendingSsdDraw {
                        window_id: win_id,
                        pose,
                        start,
                        end,
                    })
                }
            } else {
                None
            };
            window_ssd_specs.insert(win_id, (spec, pending_draw));
        }

        // 4. Inspect visible shell panels per layer (back-to-front) and check if any panel needs
        //    frosted-glass backdrop blur.
        let isolating_window = options.only_window.is_some();
        let has_fullscreen = state.core.has_active_fullscreen();
        let panel_specs = collect_visible_panel_draws(
            state,
            panel_host_ref,
            &tokens,
            output_size,
            isolating_window,
            has_fullscreen,
            options.exclude_capture_ui,
        );

        let any_panel_wants_blur = panel_specs.iter().any(|p| p.blur_region.blur_px > 0);
        let target_supports_sampling = target_texture
            .is_some_and(|tex| tex.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING));
        let use_intermediate = any_panel_wants_blur && !target_supports_sampling;

        // Move the pooled intermediate target out of `self` temporarily so `&mut self` calls
        // (`active_crossfade`, `compositor.encode_pass`) never conflict with `&active_view`.
        let taken_intermediate = if use_intermediate {
            Some(self.take_or_create_intermediate_target(ctx, out_w, out_h, target_format))
        } else {
            None
        };

        let clear_color = [
            tokens.surface.base.r,
            tokens.surface.base.g,
            tokens.surface.base.b,
            1.0,
        ];
        let ssd_metrics = SsdMetrics::from_tokens(&tokens);

        let active_view = taken_intermediate.as_ref().map_or(target_view, |t| &t.view);

        let mut scene_passes_encoded = 0_usize;
        let mut total_blur_stats = BlurPassStats {
            output_pixels: u64::from(out_w) * u64::from(out_h),
            ..BlurPassStats::default()
        };
        let mut has_cleared_target = false;

        let mut pending_items: Vec<SceneItem<'_>> =
            Vec::with_capacity(ordered_windows.len() * 4 + 16);

        // Pre-resolve active crossfades so we don't need `&mut self` while `pending_items`
        // borrows `&self.ssd_instance_scratch`.
        let mut active_fades: HashMap<WindowId, ActiveCrossfadeDraw> = HashMap::new();
        for &(win_id, _, _, _) in &ordered_windows {
            if let Some(fade) = self.active_crossfade(win_id, now) {
                active_fades.insert(win_id, fade);
            }
        }

        // Helper to flush `pending_items` to `active_view` via `SceneCompositor::encode_pass`.
        macro_rules! flush_scene_items {
            ($force_clear_if_uninitialized:expr) => {{
                let must_run = !pending_items.is_empty()
                    || ($force_clear_if_uninitialized && !has_cleared_target);
                if must_run {
                    let load_op = if has_cleared_target {
                        SceneLoadOp::Load
                    } else {
                        has_cleared_target = true;
                        SceneLoadOp::Clear
                    };
                    let frame = SceneFrame {
                        output_width: out_w,
                        output_height: out_h,
                        clear_color,
                        items: &pending_items,
                    };
                    let mut resources = SceneResources {
                        dmabufs: Some(&self.dmabuf_cache),
                        shm: Some(&self.shm_cache),
                        single_pixel: Some(&self.single_pixel_cache),
                        panels: Some(panel_host_ref),
                        external_views: &[],
                        ssd_atlas: Some(self.ssd_builder.atlas_mut()),
                    };
                    let res = self.compositor.encode_pass(
                        ctx,
                        &mut encoder,
                        active_view,
                        target_format,
                        &frame,
                        &mut resources,
                        load_op,
                    );
                    if let Err(err) = res {
                        if let Some(inter) = taken_intermediate {
                            self.intermediate_target = Some(inter);
                        }
                        return Err(err);
                    }
                    scene_passes_encoded += 1;
                    pending_items.clear();
                }
            }};
        }

        // Helper to emit all visible panels belonging to `layer` (with flush-before-blur/shadow).
        macro_rules! emit_panel_layer {
            ($layer:expr) => {{
                for panel in panel_specs.iter().filter(|p| p.layer == $layer) {
                    let needs_backdrop = panel.blur_region.blur_px > 0
                        || (panel.blur_region.shadow_radius_px > 0.0
                            && panel.blur_region.shadow_color[3] > 0.0);
                    if needs_backdrop {
                        flush_scene_items!(true);
                        match self.backdrop_blur.encode_region_backdrop(
                            ctx,
                            &mut encoder,
                            active_view,
                            active_view,
                            target_format,
                            output_size,
                            &panel.blur_region,
                        ) {
                            Ok(stats) => total_blur_stats.accumulate(stats),
                            Err(err) => {
                                if let Some(inter) = taken_intermediate {
                                    self.intermediate_target = Some(inter);
                                }
                                return Err(err);
                            }
                        }
                    }
                    let mut quad = SceneQuad::new(WindowPose {
                        rect: panel.rect,
                        scale: 1.0,
                        anchor: Anchor::default(),
                        rotation: 0.0,
                        z_index: 0,
                        opacity: f32::from(panel.glass.opacity_u8) / 255.0,
                        decorations: DecorationStyle::None,
                    });
                    quad.corner_radius_px = panel.blur_region.corner_radius_px;
                    pending_items.push(SceneItem::TexturedQuad {
                        texture: SceneTextureKey::ShellPanel(panel.panel_id),
                        quad,
                    });
                }
            }};
        }

        // Layer 1 & 2: Background & Bottom shell panels behind managed windows.
        emit_panel_layer!(PanelLayer::Background);
        emit_panel_layer!(PanelLayer::Bottom);

        // Layer 3: Managed windows back-to-front (grow pads, client surface + subsurfaces,
        // zero-copy resize crossfade, and in-compositor Rune SSD chrome).
        let pad_color = [
            tokens.surface.base.r,
            tokens.surface.base.g,
            tokens.surface.base.b,
            tokens.surface.base.a,
        ];
        for &(win_id, pose, committed_size, is_fullscreen) in &ordered_windows {
            let (insets, content_radius_px, pending_ssd) =
                if let Some((spec, pending)) = window_ssd_specs.get(&win_id) {
                    let insets = ssd_metrics.insets(spec.style, spec.state);
                    let radius = if is_fullscreen {
                        0.0
                    } else {
                        ssd_metrics.content_radius(spec.style, spec.state)
                    };
                    (insets, radius, *pending)
                } else {
                    (kylver_ssd::SsdInsets::ZERO, 0.0, None)
                };

            let content_rect = insets.content_rect(pose.rect);

            // 3a. Exposed growing backdrop pad strips (`surface.base`) behind client surfaces.
            for strip in compute_logical_pad_strips(content_rect, committed_size)
                .into_iter()
                .flatten()
            {
                pending_items.push(SceneItem::SolidRect {
                    pose: child_pose_sharing_pivot(pose, strip),
                    corner_radius_px: 0.0,
                    color: pad_color,
                });
            }

            // 3b. Live client surface (plus any attached subsurfaces) clipped 1:1 to content_rect.
            if let Some(window) = state.windows.get(&win_id)
                && let Some(wl_surface) = window.wl_surface()
            {
                let geo_offset = match window {
                    ManagedWindow::Wayland(_) => window_geometry_offset(&wl_surface),
                    ManagedWindow::X11(_) => (0, 0).into(),
                };

                if let Some(resolved) = synced.get(&wl_surface)
                    && let Some((draw_rect, uv_rect)) = compute_native_cropped_quad(
                        content_rect,
                        resolved.surface_size,
                        resolved.src_uv,
                        geo_offset,
                    )
                {
                    let mut quad = SceneQuad::new(child_pose_sharing_pivot(pose, draw_rect));
                    quad.corner_radius_px = content_radius_px;
                    quad.uv_rect = uv_rect;
                    pending_items.push(SceneItem::TexturedQuad {
                        texture: resolved.texture_key,
                        quad,
                    });
                }

                // Render child subsurfaces relative to the main surface origin.
                for (sub_surface, sub_offset) in collect_child_subsurfaces(&wl_surface) {
                    let Some(resolved) = synced.get(&sub_surface) else {
                        continue;
                    };
                    let sub_x = content_rect.x + (sub_offset.x - geo_offset.x) as f32;
                    let sub_y = content_rect.y + (sub_offset.y - geo_offset.y) as f32;
                    let sub_w = resolved.surface_size.0.max(1) as f32;
                    let sub_h = resolved.surface_size.1.max(1) as f32;
                    let sub_rect = Rect::new(sub_x, sub_y, sub_w, sub_h);
                    if let Some((clipped_rect, clipped_uv)) =
                        clip_rect_with_uv(sub_rect, resolved.src_uv, content_rect)
                    {
                        let mut quad = SceneQuad::new(child_pose_sharing_pivot(pose, clipped_rect));
                        quad.uv_rect = clipped_uv;
                        pending_items.push(SceneItem::TexturedQuad {
                            texture: resolved.texture_key,
                            quad,
                        });
                    }
                }
            }

            // 3c. Optional zero-copy ease-out resize crossfade over the live resized frame.
            if let Some(&fade) = active_fades.get(&win_id)
                && let Some((draw_rect, uv_rect)) = compute_native_cropped_quad(
                    content_rect,
                    fade.surface_size,
                    fade.src_uv,
                    fade.geo_offset,
                )
            {
                let mut quad = SceneQuad::new(child_pose_sharing_pivot(pose, draw_rect));
                quad.corner_radius_px = content_radius_px;
                quad.uv_rect = uv_rect;
                quad.opacity_override = Some(fade.alpha * pose.opacity);
                pending_items.push(SceneItem::TexturedQuad {
                    texture: fade.texture_key,
                    quad,
                });
            }

            // 3d. In-compositor Rune SSD chrome (tiling border, tab strip, or floating titlebar).
            if let Some(ssd) = pending_ssd {
                pending_items.push(SceneItem::SsdOverlay(SsdDrawItem {
                    window_id: ssd.window_id,
                    pose: ssd.pose,
                    instances: &self.ssd_instance_scratch[ssd.start..ssd.end],
                }));
            }
        }

        // Layer 4: Docked status bar panels (above windows, hidden during fullscreen).
        emit_panel_layer!(PanelLayer::Bar);

        // Layer 5: Active `xdg_popup` trees (unclipped by parent window bounds).
        for &(win_id, pose, _, _) in &ordered_windows {
            let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
                continue;
            };
            let win_x = pose.rect.x.round() as i32;
            let win_y = pose.rect.y.round() as i32;
            for (popup, popup_loc) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                let popup_geo_loc = popup.geometry().loc;
                let px = win_x + popup_loc.x - popup_geo_loc.x;
                let py = win_y + popup_loc.y - popup_geo_loc.y;
                push_surface_tree_items(
                    &mut pending_items,
                    popup.wl_surface(),
                    (px, py),
                    pose.opacity,
                    &synced,
                );
            }
        }

        // Layer 6: XWayland override-redirect windows (menus, tooltips, dropdowns).
        if !isolating_window {
            for or_win in &state.override_redirect_windows {
                if !or_win.alive() {
                    continue;
                }
                let Some(wl_surface) = or_win.wl_surface() else {
                    continue;
                };
                let geo = or_win.geometry();
                push_surface_tree_items(
                    &mut pending_items,
                    &wl_surface,
                    (geo.loc.x, geo.loc.y),
                    1.0,
                    &synced,
                );
            }
        }

        // Layer 7 & 8: Top & Overlay shell panels (popovers, Start Menu, modals, HUDs).
        emit_panel_layer!(PanelLayer::Top);
        emit_panel_layer!(PanelLayer::Overlay);

        // Layer 9: Drag-and-drop preview icon beneath pointer cursor.
        if let Some(ref dnd_icon) = state.dnd_icon
            && dnd_icon.surface.alive()
        {
            let icon_x = state.pointer_location.x.round() as i32 + dnd_icon.offset.x;
            let icon_y = state.pointer_location.y.round() as i32 + dnd_icon.offset.y;
            push_surface_tree_items(
                &mut pending_items,
                &dnd_icon.surface,
                (icon_x, icon_y),
                1.0,
                &synced,
            );
        }

        // Layer 10: Pointer cursor on top.
        if options.include_cursor {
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
                    let before = pending_items.len();
                    push_surface_tree_items(
                        &mut pending_items,
                        cursor_surface,
                        (cx, cy),
                        1.0,
                        &synced,
                    );
                    if pending_items.len() == before {
                        push_software_cursor_item(&mut pending_items, state.pointer_location);
                    }
                }
                _ => {
                    push_software_cursor_item(&mut pending_items, state.pointer_location);
                }
            }
        }

        // Flush remaining items (and guarantee at least one Clear pass even for an empty scene).
        flush_scene_items!(true);
        let _ = has_cleared_target;

        // If we rendered into an intermediate blur-capable texture, blit it cleanly onto
        // `target_view` inside the exact same `CommandEncoder` (still 1 queue submit!).
        if let Some(inter) = taken_intermediate {
            let blit_item = [SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
                quad: SceneQuad::new(WindowPose {
                    rect: Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
                    scale: 1.0,
                    anchor: Anchor::default(),
                    rotation: 0.0,
                    z_index: 0,
                    opacity: 1.0,
                    decorations: DecorationStyle::None,
                }),
            }];
            let blit_frame = SceneFrame {
                output_width: out_w,
                output_height: out_h,
                clear_color,
                items: &blit_item,
            };
            let external = [(
                INTERMEDIATE_SCENE_VIEW_ID,
                ExternalTextureRef {
                    view: &inter.view,
                    generation: inter.generation,
                },
            )];
            let mut resources = SceneResources {
                external_views: &external,
                ..SceneResources::default()
            };
            let blit_res = self.compositor.encode_pass(
                ctx,
                &mut encoder,
                target_view,
                target_format,
                &blit_frame,
                &mut resources,
                SceneLoadOp::Clear,
            );
            self.intermediate_target = Some(inter);
            blit_res?;
            scene_passes_encoded += 1;
        }

        // 6. Bracket with DMA-BUF foreign-queue acquire/release barriers and submit ALL command
        //    buffers in ONE `ctx.queue().submit(...)` call!
        let active_dmabuf_textures: Vec<&ImportedClientTexture> = synced
            .active_dmabuf_ids
            .iter()
            .filter_map(|&id| self.dmabuf_cache.get(id))
            .collect();
        let active_dmabuf_count = active_dmabuf_textures.len();

        let acquire_cmd = encode_foreign_queue_acquire(ctx, &active_dmabuf_textures);
        let scene_cmd = encoder.finish();
        let release_cmd = encode_foreign_queue_release(ctx, &active_dmabuf_textures);

        let mut submit_batch: Vec<wgpu::CommandBuffer> = Vec::with_capacity(3);
        if let Some(cmd) = acquire_cmd {
            submit_batch.push(cmd);
        }
        submit_batch.push(scene_cmd);
        if let Some(cmd) = release_cmd {
            submit_batch.push(cmd);
        }
        let _submission = ctx.queue().submit(submit_batch);

        Ok(StageBFrameReport {
            dirty_panels_encoded,
            scene_passes_encoded,
            blur_stats: total_blur_stats,
            compositor_stats: self.compositor.stats(),
            active_dmabuf_count,
            used_intermediate_blur_target: use_intermediate,
        })
    }

    /// Resets every GPU cache, pipeline, pooled render target, SSD renderer, and capture readback
    /// ring cleanly on `GPU_LOST`, triggers [`MemfdPanelHost::handle_gpu_reset`], and rebuilds
    /// [`SceneCompositor`] on the recreated [`VulkanHostContext`].
    ///
    /// # Errors
    /// Returns [`GpuError`] if recreating `panel_host` or `SceneCompositor` fails.
    pub fn reset_for_gpu_lost(&mut self, panel_host: &mut MemfdPanelHost) -> Result<(), GpuError> {
        self.dmabuf_cache.clear();
        self.shm_cache.clear();
        self.single_pixel_cache.clear();
        self.backdrop_blur.invalidate();
        self.capture_readback.reset_for_gpu_lost();
        self.ssd_builder.invalidate_all();
        self.scanout_stats.reset();
        self.buffer_ids.clear();
        self.shm_commits.clear();
        self.window_snapshots.clear();
        self.crossfades.clear();
        self.cursor_uploaded = false;
        self.intermediate_target = None;
        self.capture_target = None;

        panel_host.handle_gpu_reset()?;
        self.compositor.reset_for_gpu_lost(panel_host.context())?;
        Ok(())
    }

    /// Synchronous offscreen capture helper used by [`crate::capture`] for screenshots and
    /// `zwlr_screencopy_v1`: reuses `rendered_output` directly when eligible (zero redundant
    /// full-scene re-render) or renders a capture-filtered frame into the pooled offscreen
    /// `Rgba8Unorm` capture texture.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering or reading back the capture region fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "capture helper threads state, panel host, optional rendered output, size, crop, options, and cursor flag"
    )]
    pub(crate) fn capture_region_sync_for_state(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        output_size: (u32, u32),
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let can_reuse_rendered = can_reuse_rendered_output(
            state,
            rendered_output,
            output_size,
            options,
            rendered_has_cursor,
        );
        if can_reuse_rendered && let Some((tex, fmt, size)) = rendered_output {
            return self.capture_readback.read_region_sync(
                panel_host.context(),
                tex,
                fmt,
                size,
                crop,
            );
        }

        // Render capture-filtered scene into pooled offscreen Rgba8Unorm capture target.
        let (out_w, out_h) = output_size;
        let target = self.take_or_create_capture_target(panel_host.context(), out_w, out_h)?;
        let render_res = self.render_frame_into_view(
            state,
            panel_host,
            &target.view,
            Some(&target.texture),
            target.format,
            (target.width, target.height),
            options,
        );
        let read_res = match render_res {
            Ok(_report) => self.capture_readback.read_region_sync(
                panel_host.context(),
                &target.texture,
                target.format,
                (target.width, target.height),
                crop,
            ),
            Err(err) => Err(err),
        };
        self.capture_target = Some(target);
        read_res
    }

    /// Non-blocking asynchronous capture copy helper used by [`crate::capture`] for active video
    /// recordings. Reuses `rendered_output` when eligible or renders a filtered scene into the
    /// pooled capture target, encodes a staging copy, submits it, and begins async `MAP_READ`.
    ///
    /// Returns `Ok(None)` if all staging slots are currently busy (backpressure).
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering or encoding the staging copy fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "async capture helper threads state, panel host, optional rendered output, size, crop, options, and cursor flag"
    )]
    pub(crate) fn start_capture_region_async_for_state(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        output_size: (u32, u32),
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
    ) -> Result<Option<CaptureSlotTicket>, GpuError> {
        if self.capture_readback.idle_slot_count() == 0 {
            return Ok(None);
        }

        let can_reuse_rendered = can_reuse_rendered_output(
            state,
            rendered_output,
            output_size,
            options,
            rendered_has_cursor,
        );
        if can_reuse_rendered && let Some((tex, fmt, size)) = rendered_output {
            let ctx = panel_host.context();
            let mut encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kylver-capture-async-copy"),
                    });
            let ticket =
                self.capture_readback
                    .encode_copy(ctx, &mut encoder, tex, fmt, size, crop)?;
            let _submission = ctx.queue().submit([encoder.finish()]);
            self.capture_readback.begin_map(ticket);
            return Ok(Some(ticket));
        }

        let (out_w, out_h) = output_size;
        let target = self.take_or_create_capture_target(panel_host.context(), out_w, out_h)?;
        let render_res = self.render_frame_into_view(
            state,
            panel_host,
            &target.view,
            Some(&target.texture),
            target.format,
            (target.width, target.height),
            options,
        );
        let encode_res = match render_res {
            Ok(_report) => {
                let ctx = panel_host.context();
                let mut encoder =
                    ctx.device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("kylver-capture-async-copy-offscreen"),
                        });
                let ticket = self.capture_readback.encode_copy(
                    ctx,
                    &mut encoder,
                    &target.texture,
                    target.format,
                    (target.width, target.height),
                    crop,
                )?;
                let _submission = ctx.queue().submit([encoder.finish()]);
                self.capture_readback.begin_map(ticket);
                Ok(Some(ticket))
            }
            Err(err) => Err(err),
        };
        self.capture_target = Some(target);
        encode_res
    }

    fn take_or_create_capture_target(
        &mut self,
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
    ) -> Result<PooledRenderTarget, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        let format = wgpu::TextureFormat::Rgba8Unorm;
        if let Some(existing) = self.capture_target.take()
            && existing.matches(width, height, format)
        {
            return Ok(existing);
        }
        let generation = self.allocate_target_generation();
        Ok(PooledRenderTarget::new(
            ctx.device(),
            "kylver-stage-b-capture-target",
            width,
            height,
            format,
            generation,
        ))
    }

    fn take_or_create_intermediate_target(
        &mut self,
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> PooledRenderTarget {
        if let Some(existing) = self.intermediate_target.take()
            && existing.matches(width, height, format)
        {
            return existing;
        }
        let generation = self.allocate_target_generation();
        PooledRenderTarget::new(
            ctx.device(),
            "kylver-stage-b-intermediate-blur-target",
            width,
            height,
            format,
            generation,
        )
    }

    fn allocate_target_generation(&mut self) -> u64 {
        let generation = self.next_target_generation;
        self.next_target_generation = self.next_target_generation.wrapping_add(1).max(1);
        generation
    }

    fn get_or_assign_buffer_id(&mut self, object_id: &ObjectId) -> ClientBufferId {
        if let Some(&id) = self.buffer_ids.get(object_id) {
            return id;
        }
        let id = ClientBufferId(self.next_buffer_id);
        self.next_buffer_id = self.next_buffer_id.wrapping_add(1).max(1);
        // Never collide with the reserved software cursor sentinel.
        if self.next_buffer_id == SOFTWARE_CURSOR_BUFFER_ID.0 {
            self.next_buffer_id = 1;
        }
        self.buffer_ids.insert(object_id.clone(), id);
        id
    }

    fn ensure_software_cursor_uploaded(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        if self.cursor_uploaded && self.shm_cache.contains(SOFTWARE_CURSOR_BUFFER_ID) {
            return Ok(());
        }
        let rgba = default_cursor_rgba();
        let width = u32::try_from(CURSOR_WIDTH).unwrap_or(16);
        let height = u32::try_from(CURSOR_HEIGHT).unwrap_or(22);
        let _ = self.shm_cache.upload_full(
            ctx,
            SOFTWARE_CURSOR_BUFFER_ID,
            width,
            height,
            width * 4,
            ShmPixelFormat::Abgr8888,
            &rgba,
        )?;
        self.cursor_uploaded = true;
        Ok(())
    }

    fn prune_closed_windows(&mut self, live_ids: &HashSet<WindowId>) {
        self.window_snapshots.retain(|id, _| live_ids.contains(id));
        self.crossfades.retain(|id, _| live_ids.contains(id));
        self.ssd_builder.retain_windows(|id| live_ids.contains(&id));
        self.compositor
            .retain_ssd_windows(|id| live_ids.contains(&id));
    }

    fn sync_shell_panels_to_host(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
    ) -> Result<(), GpuError> {
        for removed_id in state.shell.take_removed_panel_ids() {
            let _ = panel_host.unregister_panel(removed_id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ShellPanel(removed_id));
        }

        let mut deferred_frame_dones: Vec<(PanelId, u32, u32)> = Vec::new();
        for panel in state.shell.panels_mut() {
            if !panel.visible && panel.pending_commit.is_none() {
                continue;
            }
            let width = panel.geometry.width.max(1);
            let height = panel.geometry.height.max(1);

            if panel_host.panel(panel.id).is_none() {
                if let Err(err) =
                    panel_host.register_panel(panel.id, &panel.panel_key, width, height)
                {
                    if matches!(err, GpuError::DeviceLost) {
                        return Err(GpuError::DeviceLost);
                    }
                    warn!(
                        panel = %panel.id,
                        key = %panel.panel_key,
                        error = %err,
                        "failed to register out-of-process shell panel on Stage B MemfdPanelHost"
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
                    return Err(GpuError::DeviceLost);
                }
                warn!(panel = %panel.id, width, height, error = %err, "failed to resize shell panel");
            }

            if let Some(ring) = panel.pending_ring.take()
                && let Err(err) = panel_host.attach_ring(panel.id, ring)
            {
                warn!(panel = %panel.id, error = %err, "failed to attach memfd ring on Stage B MemfdPanelHost");
            }

            if let Some(commit) = panel.pending_commit.take() {
                match panel_host.queue_commit(panel.id, commit) {
                    Ok(()) => {
                        panel.last_frame_seq = Some(commit.frame_seq);
                        if panel.visible {
                            deferred_frame_dones.push((
                                panel.id,
                                commit.slot_idx,
                                commit.frame_seq,
                            ));
                        } else if panel.resource.is_alive() {
                            panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                        }
                    }
                    Err(GpuError::DeviceLost) => return Err(GpuError::DeviceLost),
                    Err(err) => {
                        warn!(
                            panel = %panel.id,
                            frame_seq = commit.frame_seq,
                            error = %err,
                            "failed to queue shell panel commit on Stage B MemfdPanelHost"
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

        Ok(())
    }

    fn sync_single_surface(
        &mut self,
        ctx: &VulkanHostContext,
        surface: &WlSurface,
    ) -> Option<ResolvedSurfaceBuffer> {
        let surface_id = surface.id();
        let prev_shm_commit = self.shm_commits.get(&surface_id).copied();

        let extracted = extract_surface_buffer_state(surface, prev_shm_commit)?;
        let buffer_id = self.get_or_assign_buffer_id(&extracted.wl_buffer.id());

        // 1. DMA-BUF fast path (zero-copy external memory import).
        if let Ok(dmabuf) = get_dmabuf(&extracted.wl_buffer) {
            let width = u32::try_from(dmabuf.size().w).ok()?;
            let height = u32::try_from(dmabuf.size().h).ok()?;
            if width == 0 || height == 0 {
                return None;
            }
            let fmt = dmabuf.format();
            let fourcc = fmt.code as u32;
            let modifier = u64::from(fmt.modifier);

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

            match self.dmabuf_cache.get_or_import(ctx, buffer_id, &desc) {
                Ok(imported) => {
                    let is_opaque = extracted.is_opaque || imported.format().is_opaque;
                    return Some(ResolvedSurfaceBuffer {
                        texture_key: SceneTextureKey::ClientBuffer(buffer_id),
                        buffer_id,
                        buffer_size: (width, height),
                        surface_size: extracted.surface_size,
                        src_uv: extracted.src_uv,
                        commit: extracted.commit,
                        is_dmabuf: true,
                        dmabuf_format: Some((fourcc, modifier)),
                        buffer_transform: extracted.buffer_transform,
                        is_opaque,
                    });
                }
                Err(err) => {
                    debug!(
                        buffer = %buffer_id,
                        error = %err,
                        "DMA-BUF import failed for client surface"
                    );
                    return None;
                }
            }
        }

        // 2. `wp_single_pixel_buffer_v1` fast path (cached 1×1 texture).
        if let Ok(spb) = get_single_pixel_buffer(&extracted.wl_buffer) {
            let rgba = SinglePixelTextureCache::rgba8_from_wp_u32(spb.r, spb.g, spb.b, spb.a);
            if let Err(err) = self.single_pixel_cache.get_or_create(ctx, rgba) {
                debug!(error = %err, "single-pixel texture cache creation failed");
                return None;
            }
            return Some(ResolvedSurfaceBuffer {
                texture_key: SceneTextureKey::SinglePixel(rgba),
                buffer_id,
                buffer_size: (1, 1),
                surface_size: extracted.surface_size,
                src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
                commit: extracted.commit,
                is_dmabuf: false,
                dmabuf_format: None,
                buffer_transform: extracted.buffer_transform,
                is_opaque: rgba[3] == u8::MAX,
            });
        }

        // 3. `wl_shm` CPU buffer path (skip upload if commit unchanged and already cached).
        let already_current =
            prev_shm_commit == Some(extracted.commit) && self.shm_cache.contains(buffer_id);
        if already_current && let Some(cached) = self.shm_cache.get(buffer_id) {
            return Some(ResolvedSurfaceBuffer {
                texture_key: SceneTextureKey::ShmBuffer(buffer_id),
                buffer_id,
                buffer_size: (cached.width(), cached.height()),
                surface_size: extracted.surface_size,
                src_uv: extracted.src_uv,
                commit: extracted.commit,
                is_dmabuf: false,
                dmabuf_format: None,
                buffer_transform: extracted.buffer_transform,
                is_opaque: extracted.is_opaque || cached.format().is_opaque,
            });
        }

        match copy_wl_shm_buffer_bytes(&extracted.wl_buffer) {
            Ok(shm_copy) => {
                let upload_res =
                    if !extracted.damage_rects.is_empty() && self.shm_cache.contains(buffer_id) {
                        self.shm_cache.upload_damage(
                            ctx,
                            buffer_id,
                            shm_copy.width,
                            shm_copy.height,
                            shm_copy.stride,
                            shm_copy.format,
                            &shm_copy.bytes,
                            &extracted.damage_rects,
                        )
                    } else {
                        self.shm_cache.upload_full(
                            ctx,
                            buffer_id,
                            shm_copy.width,
                            shm_copy.height,
                            shm_copy.stride,
                            shm_copy.format,
                            &shm_copy.bytes,
                        )
                    };
                match upload_res {
                    Ok(imported) => {
                        self.shm_commits.insert(surface_id, extracted.commit);
                        Some(ResolvedSurfaceBuffer {
                            texture_key: SceneTextureKey::ShmBuffer(buffer_id),
                            buffer_id,
                            buffer_size: (shm_copy.width, shm_copy.height),
                            surface_size: extracted.surface_size,
                            src_uv: extracted.src_uv,
                            commit: extracted.commit,
                            is_dmabuf: false,
                            dmabuf_format: None,
                            buffer_transform: extracted.buffer_transform,
                            is_opaque: extracted.is_opaque || imported.format().is_opaque,
                        })
                    }
                    Err(err) => {
                        trace!(buffer = %buffer_id, error = %err, "wl_shm upload failed");
                        None
                    }
                }
            }
            Err(err) => {
                trace!(buffer = %buffer_id, error = %err, "skipping unsupported wl_buffer");
                None
            }
        }
    }

    fn update_window_snapshots(
        &mut self,
        state: &KylverState,
        synced: &SyncedSurfaceBuffers,
        now: Instant,
    ) {
        for win in state.core.windows_back_to_front() {
            let Some(managed) = state.windows.get(&win.id) else {
                continue;
            };
            let Some(wl_surface) = managed.wl_surface() else {
                continue;
            };
            let Some(resolved) = synced.get(&wl_surface) else {
                continue;
            };

            let geo_offset = match managed {
                ManagedWindow::Wayland(_) => window_geometry_offset(&wl_surface),
                ManagedWindow::X11(_) => (0, 0).into(),
            };

            let matches_prev = self.window_snapshots.get(&win.id).is_some_and(|prev| {
                prev.commit == resolved.commit
                    && prev.committed_size == win.committed_size
                    && prev.texture_key == resolved.texture_key
            });
            if matches_prev {
                continue;
            }

            if let Some(prev) = self.window_snapshots.get(&win.id)
                && prev.committed_size != win.committed_size
                && prev.committed_size.width > 0
                && prev.committed_size.height > 0
                && win.committed_size.width > 0
                && win.committed_size.height > 0
                && prev.texture_key != resolved.texture_key
            {
                self.crossfades.insert(
                    win.id,
                    StageBResizeCrossfade {
                        old_texture_key: prev.texture_key,
                        old_surface_size: prev.surface_size,
                        old_src_uv: prev.src_uv,
                        old_geo_offset: prev.geo_offset,
                        started_at: now,
                        duration: RESIZE_CROSSFADE_DURATION,
                    },
                );
            }

            self.window_snapshots.insert(
                win.id,
                StageBWindowSnapshot {
                    commit: resolved.commit,
                    committed_size: win.committed_size,
                    texture_key: resolved.texture_key,
                    surface_size: resolved.surface_size,
                    src_uv: resolved.src_uv,
                    geo_offset,
                },
            );
        }
    }

    fn active_crossfade(&mut self, win_id: WindowId, now: Instant) -> Option<ActiveCrossfadeDraw> {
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
        self.crossfades.get(&win_id).map(|f| ActiveCrossfadeDraw {
            texture_key: f.old_texture_key,
            surface_size: f.old_surface_size,
            src_uv: f.old_src_uv,
            geo_offset: f.old_geo_offset,
            alpha,
        })
    }
}

struct PanelDrawSpec {
    panel_id: PanelId,
    layer: PanelLayer,
    rect: Rect,
    glass: PanelGlassSpec,
    blur_region: BackdropBlurRegion,
}

fn collect_visible_panel_draws(
    state: &KylverState,
    panel_host: &MemfdPanelHost,
    tokens: &SemanticTokens,
    output_size: (u32, u32),
    isolating_window: bool,
    has_fullscreen: bool,
    exclude_capture_ui: bool,
) -> Vec<PanelDrawSpec> {
    if isolating_window {
        return Vec::new();
    }

    // Reverse front-to-back order to get deterministic back-to-front painter's order.
    let mut panels_btf = state.shell.visible_panels_front_to_back();
    panels_btf.reverse();

    let mut out = Vec::with_capacity(panels_btf.len());
    for panel in panels_btf {
        if has_fullscreen && matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top) {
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
        let Some(host_surface) = panel_host.panel(panel.id) else {
            continue;
        };
        if host_surface.texture_view().is_none() {
            continue;
        }

        let rect = panel_geometry_rect(panel);
        let glass = host_surface.glass_spec();
        let effective_glass = if glass.blur_px > 0 || glass.opacity_u8 != u8::MAX {
            glass
        } else {
            panel.last_glass
        };

        let is_full_width_bar =
            panel.role == PanelRole::Bar && panel.geometry.width >= output_size.0;
        let is_fullscreen_panel =
            panel.geometry.width >= output_size.0 && panel.geometry.height >= output_size.1;

        let corner_radius_px = if is_full_width_bar || is_fullscreen_panel {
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
        // Keep frosted-glass tint subtle so the live blurred scene shows cleanly behind the
        // panel's own Rune surface.
        let glass_tint_alpha = (1.0 - tokens.transparency.surface_opacity).clamp(0.08, 0.35);
        let tint = Rgba {
            r: base_tint.r,
            g: base_tint.g,
            b: base_tint.b,
            a: glass_tint_alpha,
        };

        // Apply analytical drop shadows only to floating Top/Overlay panels (not bars, wallpapers,
        // or fullscreen capture overlays).
        let wants_shadow = matches!(panel.layer, PanelLayer::Top | PanelLayer::Overlay)
            && !is_fullscreen_panel
            && !is_full_width_bar
            && !matches!(
                panel.panel_key.as_str(),
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
            );
        let shadow_color = if wants_shadow {
            Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.38,
            }
        } else {
            Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        };
        let mut effects = tokens.effects;
        if !wants_shadow {
            effects.shadow_blur = 0.0;
        }

        let blur_region = BackdropBlurRegion::from_tokens(
            rect,
            corner_radius_px,
            effective_glass,
            &tokens.transparency,
            &effects,
            tint,
            shadow_color,
        );

        out.push(PanelDrawSpec {
            panel_id: panel.id,
            layer: panel.layer,
            rect,
            glass: effective_glass,
            blur_region,
        });
    }

    out
}

fn can_reuse_rendered_output(
    state: &KylverState,
    rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    output_size: (u32, u32),
    options: StageBRenderOptions,
    rendered_has_cursor: bool,
) -> bool {
    let Some((tex, fmt, size)) = rendered_output else {
        return false;
    };
    if size != output_size {
        return false;
    }
    if !tex.usage().contains(wgpu::TextureUsages::COPY_SRC) {
        return false;
    }
    if CapturePixelFormat::from_wgpu_format(fmt).is_err() {
        return false;
    }
    if options.only_window.is_some() {
        return false;
    }
    if options.include_cursor != rendered_has_cursor {
        return false;
    }
    if options.exclude_capture_ui && has_visible_capture_ui(state) {
        return false;
    }
    true
}

/// Returns `true` if either `capture-overlay` or `capture-hud` is currently visible.
#[must_use]
pub(crate) fn has_visible_capture_ui(state: &KylverState) -> bool {
    state.shell.panels().any(|panel| {
        panel.visible
            && matches!(
                panel.panel_key.as_str(),
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
            )
    })
}

fn panel_geometry_rect(panel: &ShellPanelRecord) -> Rect {
    Rect::new(
        panel.geometry.x as f32,
        panel.geometry.y as f32,
        panel.geometry.width as f32,
        panel.geometry.height as f32,
    )
}

/// Computes a child [`WindowPose`] whose `rect` is `child_rect` while sharing the exact same
/// output-space scale/rotation pivot as `parent_pose`.
fn child_pose_sharing_pivot(parent_pose: WindowPose, child_rect: Rect) -> WindowPose {
    let pivot_x = parent_pose.rect.x + parent_pose.rect.width * parent_pose.anchor.x;
    let pivot_y = parent_pose.rect.y + parent_pose.rect.height * parent_pose.anchor.y;
    let anchor = if child_rect.width > f32::EPSILON && child_rect.height > f32::EPSILON {
        Anchor {
            x: (pivot_x - child_rect.x) / child_rect.width,
            y: (pivot_y - child_rect.y) / child_rect.height,
        }
    } else {
        parent_pose.anchor
    };
    WindowPose {
        rect: child_rect,
        anchor,
        ..parent_pose
    }
}

/// Computes up to two non-overlapping exposed grow-pad rectangles (`[right_strip, bottom_strip]`)
/// in logical coordinates when the committed client buffer is smaller than `content_rect`.
fn compute_logical_pad_strips(content_rect: Rect, committed: Size) -> [Option<Rect>; 2] {
    let vis_w = content_rect.width.max(0.0);
    let vis_h = content_rect.height.max(0.0);
    if vis_w <= 0.0 || vis_h <= 0.0 {
        return [None, None];
    }
    if committed.width <= 0 || committed.height <= 0 {
        return [Some(content_rect), None];
    }

    let covered_w = (committed.width as f32).clamp(0.0, vis_w);
    let covered_h = (committed.height as f32).clamp(0.0, vis_h);

    let right_strip = if vis_w > covered_w + 0.5 {
        Some(Rect::new(
            content_rect.x + covered_w,
            content_rect.y,
            vis_w - covered_w,
            vis_h,
        ))
    } else {
        None
    };

    let bottom_strip = if vis_h > covered_h + 0.5 && covered_w > 0.0 {
        Some(Rect::new(
            content_rect.x,
            content_rect.y + covered_h,
            covered_w,
            vis_h - covered_h,
        ))
    } else {
        None
    };

    [right_strip, bottom_strip]
}

/// Computes the 1:1 native drawn destination rectangle and corresponding normalized UV crop rect
/// for a client surface positioned inside `content_rect` with Wayland CSD `geo_offset`.
fn compute_native_cropped_quad(
    content_rect: Rect,
    surface_size: (i32, i32),
    src_uv: Rect,
    geo_offset: Point<i32, Logical>,
) -> Option<(Rect, Rect)> {
    let surf_w = surface_size.0 as f32;
    let surf_h = surface_size.1 as f32;
    if surf_w <= 0.0 || surf_h <= 0.0 || content_rect.width <= 0.0 || content_rect.height <= 0.0 {
        return None;
    }

    let gx = (geo_offset.x as f32).clamp(0.0, surf_w);
    let gy = (geo_offset.y as f32).clamp(0.0, surf_h);
    let avail_w = (surf_w - gx).max(0.0);
    let avail_h = (surf_h - gy).max(0.0);
    let draw_w = avail_w.min(content_rect.width);
    let draw_h = avail_h.min(content_rect.height);
    if draw_w <= 0.0 || draw_h <= 0.0 {
        return None;
    }

    let u0 = src_uv.x + (gx / surf_w) * src_uv.width;
    let v0 = src_uv.y + (gy / surf_h) * src_uv.height;
    let du = (draw_w / surf_w) * src_uv.width;
    let dv = (draw_h / surf_h) * src_uv.height;

    Some((
        Rect::new(content_rect.x, content_rect.y, draw_w, draw_h),
        Rect::new(u0, v0, du, dv),
    ))
}

fn clip_rect_with_uv(rect: Rect, uv: Rect, clip: Rect) -> Option<(Rect, Rect)> {
    if rect.width <= 0.0 || rect.height <= 0.0 || clip.width <= 0.0 || clip.height <= 0.0 {
        return None;
    }
    let x0 = rect.x.max(clip.x);
    let y0 = rect.y.max(clip.y);
    let x1 = (rect.x + rect.width).min(clip.x + clip.width);
    let y1 = (rect.y + rect.height).min(clip.y + clip.height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let fx0 = (x0 - rect.x) / rect.width;
    let fy0 = (y0 - rect.y) / rect.height;
    let fw = (x1 - x0) / rect.width;
    let fh = (y1 - y0) / rect.height;

    Some((
        Rect::new(x0, y0, x1 - x0, y1 - y0),
        Rect::new(
            uv.x + fx0 * uv.width,
            uv.y + fy0 * uv.height,
            fw * uv.width,
            fh * uv.height,
        ),
    ))
}

fn collect_child_subsurfaces(root: &WlSurface) -> Vec<(WlSurface, Point<i32, Logical>)> {
    let mut children = Vec::new();
    let root_id = root.id();
    with_surface_tree_downward(
        root,
        Point::<i32, Logical>::from((0, 0)),
        |surf, states, &parent_offset| {
            let mut offset = parent_offset;
            if surf.id() != root_id {
                let loc = states
                    .cached_state
                    .get::<SubsurfaceCachedState>()
                    .current()
                    .location;
                offset += loc;
            }
            TraversalAction::DoChildren(offset)
        },
        |surf, _, &offset| {
            if surf.id() != root_id {
                children.push((surf.clone(), offset));
            }
        },
        |_, _, _| true,
    );
    children
}

fn surface_has_subsurfaces(root: &WlSurface) -> bool {
    let root_id = root.id();
    let found = Cell::new(false);
    with_surface_tree_downward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |surf, _, ()| {
            if surf.id() != root_id {
                found.set(true);
            }
        },
        |_, _, ()| !found.get(),
    );
    found.get()
}

fn push_surface_tree_items(
    items: &mut Vec<SceneItem<'_>>,
    root: &WlSurface,
    origin: (i32, i32),
    opacity: f32,
    synced: &SyncedSurfaceBuffers,
) {
    let root_id = root.id();
    let mut entries: Vec<(WlSurface, Point<i32, Logical>)> = Vec::new();
    with_surface_tree_downward(
        root,
        Point::<i32, Logical>::from(origin),
        |surf, states, &parent_loc| {
            let mut loc = parent_loc;
            if surf.id() != root_id {
                loc += states
                    .cached_state
                    .get::<SubsurfaceCachedState>()
                    .current()
                    .location;
            }
            TraversalAction::DoChildren(loc)
        },
        |surf, _, &loc| {
            entries.push((surf.clone(), loc));
        },
        |_, _, _| true,
    );

    for (surf, loc) in entries {
        let Some(resolved) = synced.get(&surf) else {
            continue;
        };
        let w = resolved.surface_size.0.max(1) as f32;
        let h = resolved.surface_size.1.max(1) as f32;
        let mut quad = SceneQuad::new(WindowPose {
            rect: Rect::new(loc.x as f32, loc.y as f32, w, h),
            scale: 1.0,
            anchor: Anchor::default(),
            rotation: 0.0,
            z_index: 0,
            opacity,
            decorations: DecorationStyle::None,
        });
        quad.uv_rect = resolved.src_uv;
        items.push(SceneItem::TexturedQuad {
            texture: resolved.texture_key,
            quad,
        });
    }
}

fn push_software_cursor_item(
    items: &mut Vec<SceneItem<'_>>,
    pointer_location: Point<f64, Logical>,
) {
    let mut quad = SceneQuad::new(WindowPose {
        rect: Rect::new(
            pointer_location.x as f32,
            pointer_location.y as f32,
            CURSOR_WIDTH as f32,
            CURSOR_HEIGHT as f32,
        ),
        scale: 1.0,
        anchor: Anchor::default(),
        rotation: 0.0,
        z_index: 0,
        opacity: 1.0,
        decorations: DecorationStyle::None,
    });
    quad.flags = SceneQuadFlags {
        force_opaque: false,
        swap_rb: false,
        straight_alpha: true,
    };
    items.push(SceneItem::TexturedQuad {
        texture: SceneTextureKey::ShmBuffer(SOFTWARE_CURSOR_BUFFER_ID),
        quad,
    });
}

struct ExtractedSurfaceBuffer {
    wl_buffer: WlBuffer,
    surface_size: (i32, i32),
    src_uv: Rect,
    commit: CommitCounter,
    damage_rects: Vec<(u32, u32, u32, u32)>,
    buffer_transform: OutputTransform,
    is_opaque: bool,
}

fn extract_surface_buffer_state(
    surface: &WlSurface,
    prev_commit: Option<CommitCounter>,
) -> Option<ExtractedSurfaceBuffer> {
    if let Some(Some(extracted)) = with_renderer_surface_state(surface, |rs| {
        let buffer = rs.buffer()?;
        let wl_buffer: WlBuffer = (**buffer).clone();
        let buf_logical = rs.buffer_size()?;
        let view = rs.view();
        let dst = view.map(|v| v.dst).unwrap_or(buf_logical);
        let src_uv = if let Some(v) = view
            && buf_logical.w > 0
            && buf_logical.h > 0
        {
            let bw = f64::from(buf_logical.w);
            let bh = f64::from(buf_logical.h);
            Rect::new(
                (v.src.loc.x / bw).clamp(0.0, 1.0) as f32,
                (v.src.loc.y / bh).clamp(0.0, 1.0) as f32,
                (v.src.size.w / bw).clamp(0.0, 1.0) as f32,
                (v.src.size.h / bh).clamp(0.0, 1.0) as f32,
            )
        } else {
            Rect::new(0.0, 0.0, 1.0, 1.0)
        };

        let commit = rs.current_commit();
        let damage_rects: Vec<(u32, u32, u32, u32)> = rs
            .damage_since(prev_commit)
            .into_iter()
            .filter_map(|r| {
                let x = u32::try_from(r.loc.x.max(0)).ok()?;
                let y = u32::try_from(r.loc.y.max(0)).ok()?;
                let w = u32::try_from(r.size.w).ok()?;
                let h = u32::try_from(r.size.h).ok()?;
                (w > 0 && h > 0).then_some((x, y, w, h))
            })
            .collect();

        let is_opaque = rs.opaque_regions().is_some_and(|regions| {
            regions
                .iter()
                .any(|r| r.loc.x <= 0 && r.loc.y <= 0 && r.size.w >= dst.w && r.size.h >= dst.h)
        });

        Some(ExtractedSurfaceBuffer {
            wl_buffer,
            surface_size: (dst.w.max(1), dst.h.max(1)),
            src_uv,
            commit,
            damage_rects,
            buffer_transform: map_smithay_transform(rs.buffer_transform()),
            is_opaque,
        })
    }) {
        return Some(extracted);
    }

    // Fallback when `track_renderer_buffers == false` (e.g., headless unit tests): read buffer
    // directly from `SurfaceAttributes` without consuming it.
    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        let BufferAssignment::NewBuffer(ref wl_buffer) = *attrs.buffer.as_ref()? else {
            return None;
        };
        let dims = smithay::backend::renderer::buffer_dimensions(wl_buffer)?;
        let scale = attrs.buffer_scale.max(1);
        let logical_w = (dims.w / scale).max(1);
        let logical_h = (dims.h / scale).max(1);
        Some(ExtractedSurfaceBuffer {
            wl_buffer: wl_buffer.clone(),
            surface_size: (logical_w, logical_h),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: CommitCounter::default(),
            damage_rects: Vec::new(),
            buffer_transform: map_smithay_transform(attrs.buffer_transform.into()),
            is_opaque: false,
        })
    })
}

struct SurfaceScanoutInfo {
    buffer_object_id: ObjectId,
    fourcc: u32,
    modifier: u64,
    buffer_transform: OutputTransform,
    is_opaque: bool,
}

fn inspect_surface_scanout_info(surface: &WlSurface) -> Option<SurfaceScanoutInfo> {
    let extracted = extract_surface_buffer_state(surface, None)?;
    let dmabuf = get_dmabuf(&extracted.wl_buffer).ok()?;
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);
    let format_opaque = kylver_gpu::fourcc_to_client_format(fourcc).is_some_and(|f| f.is_opaque);
    Some(SurfaceScanoutInfo {
        buffer_object_id: extracted.wl_buffer.id(),
        fourcc,
        modifier,
        buffer_transform: extracted.buffer_transform,
        is_opaque: extracted.is_opaque || format_opaque,
    })
}

const fn map_smithay_transform(transform: Transform) -> OutputTransform {
    match transform {
        Transform::Normal => OutputTransform::Normal,
        Transform::_90 => OutputTransform::Rotate90,
        Transform::_180 => OutputTransform::Rotate180,
        Transform::_270 => OutputTransform::Rotate270,
        Transform::Flipped => OutputTransform::Flipped,
        Transform::Flipped90 => OutputTransform::Flipped90,
        Transform::Flipped180 => OutputTransform::Flipped180,
        Transform::Flipped270 => OutputTransform::Flipped270,
    }
}

struct CopiedShmBuffer {
    width: u32,
    height: u32,
    stride: u32,
    format: ShmPixelFormat,
    bytes: Vec<u8>,
}

/// Copies a client `wl_shm` buffer into an owned tightly-bounded `Vec<u8>` without constructing a
/// `&[u8]` slice over client-mutable shared memory.
#[expect(
    unsafe_code,
    reason = "Smithay 0.7's wl_shm::with_buffer_contents provides a raw *const u8 pointer into client shared memory; raw copy_nonoverlapping into an owned Vec avoids UB from aliased &[u8] slices"
)]
fn copy_wl_shm_buffer_bytes(buffer: &WlBuffer) -> Result<CopiedShmBuffer, String> {
    with_buffer_contents(buffer, |ptr, pool_len, data| {
        let format = map_wl_shm_format(data.format)
            .ok_or_else(|| format!("unsupported wl_shm format {:?}", data.format))?;
        let width = u32::try_from(data.width).map_err(|_| "negative wl_shm width".to_owned())?;
        let height = u32::try_from(data.height).map_err(|_| "negative wl_shm height".to_owned())?;
        let stride = u32::try_from(data.stride).map_err(|_| "negative wl_shm stride".to_owned())?;
        let offset =
            usize::try_from(data.offset).map_err(|_| "negative wl_shm offset".to_owned())?;
        if width == 0 || height == 0 {
            return Err("empty wl_shm buffer dimensions".to_owned());
        }
        let row_bytes = width
            .checked_mul(4)
            .ok_or_else(|| "wl_shm row byte overflow".to_owned())?;
        if stride < row_bytes {
            return Err("wl_shm stride smaller than row bytes".to_owned());
        }
        let byte_len = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "wl_shm buffer byte length overflow".to_owned())?;
        let end = offset
            .checked_add(byte_len)
            .ok_or_else(|| "wl_shm pool end overflow".to_owned())?;
        if end > pool_len {
            return Err("wl_shm buffer exceeds shm pool bounds".to_owned());
        }

        let mut bytes = vec![0_u8; byte_len];
        let src_ptr = ptr.wrapping_add(offset);
        // SAFETY: `offset + byte_len <= pool_len` was verified above, `src_ptr` points inside the
        // SIGBUS-guarded shm pool mapping held for this closure's duration, and `bytes` is a
        // freshly allocated disjoint Rust Vec of exact length `byte_len`.
        unsafe {
            std::ptr::copy_nonoverlapping(src_ptr, bytes.as_mut_ptr(), byte_len);
        }

        Ok(CopiedShmBuffer {
            width,
            height,
            stride,
            format,
            bytes,
        })
    })
    .map_err(|err| format!("wl_shm read error: {err:?}"))?
}

const fn map_wl_shm_format(format: wl_shm::Format) -> Option<ShmPixelFormat> {
    match format {
        wl_shm::Format::Argb8888 => Some(ShmPixelFormat::Argb8888),
        wl_shm::Format::Xrgb8888 => Some(ShmPixelFormat::Xrgb8888),
        wl_shm::Format::Abgr8888 => Some(ShmPixelFormat::Abgr8888),
        wl_shm::Format::Xbgr8888 => Some(ShmPixelFormat::Xbgr8888),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::net::UnixStream,
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    use kylver_core::{Action, Rect, Size};
    use kylver_gpu::{
        DirectScanoutDecision, DirectScanoutFallbackReason, MemfdPanelHost, OutputScanoutCaps,
        OutputTransform, PanelId, VulkanHostContext, readback_texture_rgba,
    };
    use kylver_protocol::{
        ipc::{CaptureAction, CaptureEventPayload, CaptureTarget},
        shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
        wayland::client::{
            kylver_shell_manager_v1::{
                Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
            },
            kylver_shell_panel_v1::{self, KylverShellPanelV1},
        },
    };
    use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{
            wl_compositor::WlCompositor,
            wl_registry::{self, WlRegistry},
            wl_surface::{self, WlSurface},
        },
    };

    use super::*;
    use crate::state::ClientState;

    #[derive(Clone)]
    struct TestPanelModel {
        bg: Color,
        label: &'static str,
    }

    fn test_panel_view(model: &TestPanelModel, _: &mut Cx<TestPanelModel>) -> El {
        col().w_full().h_full().fill(model.bg).child(
            el().w_full().h(28.0).child(
                text(model.label)
                    .font(TextStyle::new(16.0, 600.0))
                    .color(Color::WHITE),
            ),
        )
    }

    #[derive(Default)]
    struct MockShellClient {
        compositor: Option<WlCompositor>,
        manager: Option<KylverShellManagerV1>,
    }

    impl Dispatch<WlRegistry, ()> for MockShellClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _data: &(),
            _conn: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                if interface == "wl_compositor" && state.compositor.is_none() {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                } else if interface == "kylver_shell_manager_v1" && state.manager.is_none() {
                    state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
            }
        }
    }

    impl Dispatch<WlCompositor, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &WlCompositor,
            _event: wayland_client::protocol::wl_compositor::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<WlSurface, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &WlSurface,
            _event: wl_surface::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<KylverShellManagerV1, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &KylverShellManagerV1,
            _event: kylver_protocol::wayland::client::kylver_shell_manager_v1::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<KylverShellPanelV1, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &KylverShellPanelV1,
            _event: kylver_shell_panel_v1::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    struct MountedMockPanel {
        _surface: WlSurface,
        _panel: KylverShellPanelV1,
        _writer: ShmRingWriter,
    }

    struct MockPanelSpec<'a> {
        panel_key: &'a str,
        layer: PanelLayer,
        role: PanelRole,
        geom: (i32, i32, u32, u32),
        bg: Color,
        label: &'static str,
        glass: PanelGlassSpec,
    }

    fn mount_mock_shell_panel(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client_conn: &Connection,
        qh: &QueueHandle<MockShellClient>,
        client: &MockShellClient,
        spec: MockPanelSpec<'_>,
    ) -> MountedMockPanel {
        let compositor = client.compositor.as_ref().expect("wl_compositor bound");
        let manager = client.manager.as_ref().expect("shell manager bound");

        let surface = compositor.create_surface(qh, ());
        let panel = manager.create_panel(
            &surface,
            None,
            spec.role,
            spec.layer,
            spec.panel_key.to_owned(),
            qh,
            (),
        );
        panel.set_geometry(spec.geom.0, spec.geom.1, spec.geom.2, spec.geom.3);
        panel.set_exclusive_zone(Edge::None, 0);
        panel.set_keyboard_interactivity(KeyboardInteractivity::None);
        panel.set_visible(1);

        let mut rt = Runtime::new(
            TestPanelModel {
                bg: spec.bg,
                label: spec.label,
            },
            test_panel_view,
            (spec.geom.2 as f32, spec.geom.3 as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        rt.set_transparent(true);
        let _ = rt.frame(0.0);

        let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
        let writer = ShmRingWriter::create(spec.panel_key, layout).expect("create memfd ring");
        let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
        let inst_count = writer
            .write_slot_instances(0, inst_bytes)
            .expect("write instances");
        let atlas_h = u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
            .expect("atlas height");
        let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = rt.text.atlas.dirty.take() {
            let y1 = y1.min(atlas_h);
            let start = (y0 as usize) * (rune::text::ATLAS_SIZE as usize);
            let end = (y1 as usize) * (rune::text::ATLAS_SIZE as usize);
            writer
                .write_slot_atlas_rows(0, y0, y1, &rt.text.atlas.data[start..end])
                .expect("write atlas rows");
            (y0, y1)
        } else {
            (0, 0)
        };

        let ring_fd = writer.try_clone_fd().expect("clone ring fd");
        panel.attach_ring(
            std::os::fd::AsFd::as_fd(&ring_fd),
            u32::try_from(writer.byte_size()).expect("ring bytes fit u32"),
        );
        let commit = FrameCommitMeta {
            slot_idx: 0,
            frame_seq: 1,
            instance_count: inst_count,
            atlas_dirty_y_start: dirty_y0,
            atlas_dirty_y_end: dirty_y1,
            atlas_width: rune::text::ATLAS_SIZE,
            atlas_height: atlas_h,
            glass: spec.glass,
            wants_next_frame: false,
        };
        panel.commit_frame(
            commit.slot_idx,
            commit.frame_seq,
            commit.instance_count,
            commit.atlas_dirty_y_start,
            commit.atlas_dirty_y_end,
            commit.atlas_width,
            commit.atlas_height,
            commit.glass.blur_px,
            u32::from(commit.glass.opacity_u8),
            u32::from(commit.wants_next_frame),
        );

        client_conn.flush().expect("flush client requests");
        display
            .dispatch_clients(state)
            .expect("dispatch client requests");
        display.flush_clients().expect("flush server events");

        MountedMockPanel {
            _surface: surface,
            _panel: panel,
            _writer: writer,
        }
    }

    fn connect_mock_shell(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> (
        Connection,
        wayland_client::EventQueue<MockShellClient>,
        MockShellClient,
    ) {
        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell client");

        let conn = Connection::from_socket(client_sock).expect("client connection");
        let mut queue = conn.new_event_queue::<MockShellClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = MockShellClient::default();

        // Pump bidirectional handshake between server and client on the same thread.
        for _ in 0..8 {
            conn.flush().expect("client flush");
            display.dispatch_clients(state).expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue
                .dispatch_pending(&mut client)
                .expect("client dispatch");
            if client.compositor.is_some() && client.manager.is_some() {
                break;
            }
        }
        assert!(client.compositor.is_some(), "wl_compositor must bind");
        assert!(
            client.manager.is_some(),
            "kylver_shell_manager_v1 must bind"
        );
        (conn, queue, client)
    }

    fn create_offscreen_target(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        usage: wgpu::TextureUsages,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("stage-b-test-output"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (tex, view)
    }

    fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * width + x) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    }

    #[test]
    fn stage_b_scene_host_renders_ssd_frosted_panel_capture_exclusion_and_wgpu_capture() {
        let out_w = 320_u32;
        let out_h = 200_u32;

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-stage-b-scene-test".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // Add a floating window with Rune SSD titlebar chrome.
        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_id });
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(20.0, 20.0, 180.0, 120.0),
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // Connect a trusted mock shell client and mount:
        // 1. A translucent frosted-glass panel (`blur_px: 12`, green tint) at `(140, 60, 140, 80)`.
        // 2. A bright red `capture-overlay` panel at `(220, 10, 80, 40)` to test capture exclusion.
        let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
        let qh = queue.handle();
        let _frosted_panel = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &conn,
            &qh,
            &client,
            MockPanelSpec {
                panel_key: "frosted-card",
                layer: PanelLayer::Overlay,
                role: PanelRole::Panel,
                geom: (140, 60, 140, 80),
                bg: Color {
                    r: 0.10,
                    g: 0.65,
                    b: 0.35,
                    a: 0.65,
                },
                label: "GLASS",
                glass: PanelGlassSpec {
                    blur_px: 12,
                    opacity_u8: 220,
                },
            },
        );
        let _capture_overlay = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &conn,
            &qh,
            &client,
            MockPanelSpec {
                panel_key: CAPTURE_OVERLAY_PANEL_KEY,
                layer: PanelLayer::Overlay,
                role: PanelRole::Hud,
                geom: (220, 10, 80, 40),
                bg: Color {
                    r: 0.95,
                    g: 0.08,
                    b: 0.08,
                    a: 1.0,
                },
                label: "CAP",
                glass: PanelGlassSpec {
                    blur_px: 0,
                    opacity_u8: 255,
                },
            },
        );

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext on llvmpipe/GPU");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        // Render live display frame into a target WITHOUT `TEXTURE_BINDING` (simulating a
        // `wgpu::SurfaceTexture`) to verify automatic intermediate blur target routing in 1 submit.
        let (target_tex, target_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let report = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions::display(),
            )
            .expect("render Stage B display frame");

        assert_eq!(report.dirty_panels_encoded, 2);
        assert!(report.used_intermediate_blur_target);
        assert!(
            report.blur_stats.blur_passes_executed >= 2,
            "frosted panel must execute separable Gaussian blur passes, got {:?}",
            report.blur_stats
        );
        assert!(
            report.compositor_stats.ssd_renders_last_frame >= 1,
            "floating window must rasterize Rune SSD chrome"
        );

        let display_rgba = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
            .expect("readback display");

        // Background corner pixel at (2, 2) must match theme `surface.base` (dark slate).
        let bg = pixel_at(&display_rgba, out_w, 2, 2);
        assert!(
            bg[0] < 40 && bg[1] < 40 && bg[2] < 50 && bg[3] == 255,
            "bg={bg:?}"
        );

        // Frosted green panel interior at (210, 110) must be visibly greenish (different from bg).
        let glass_px = pixel_at(&display_rgba, out_w, 210, 110);
        assert!(
            glass_px[1] > glass_px[0] + 20 && glass_px[1] > 60,
            "expected green frosted panel pixel at (210,110), got {glass_px:?}"
        );

        // Bright red `capture-overlay` pixel at (260, 25) MUST be visible in live display frame
        // (Rune encodes linear Color(0.95, 0.08, 0.08) to sRGB ~[249, 80, 80, 255]).
        let cap_px_display = pixel_at(&display_rgba, out_w, 260, 25);
        assert!(
            cap_px_display[0] > 200
                && cap_px_display[0] > cap_px_display[1].saturating_add(100)
                && cap_px_display[3] == 255,
            "expected bright red capture-overlay pixel in display pass, got {cap_px_display:?}"
        );

        // Now render with `exclude_capture_ui = true` into a sampleable target and verify the
        // red `capture-overlay` is completely excluded while the frosted panel remains visible.
        let (filtered_tex, filtered_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let filtered_report = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &filtered_view,
                Some(&filtered_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions {
                    include_cursor: false,
                    exclude_capture_ui: true,
                    only_window: None,
                },
            )
            .expect("render capture-filtered frame");
        assert!(
            !filtered_report.used_intermediate_blur_target,
            "target with TEXTURE_BINDING must blur directly without intermediate target"
        );
        assert_eq!(
            filtered_report.dirty_panels_encoded, 0,
            "unchanged panels must do zero Rune work on subsequent frames"
        );

        let filtered_rgba =
            readback_texture_rgba(panel_host.context(), &filtered_tex, out_w, out_h)
                .expect("readback filtered");
        let cap_px_filtered = pixel_at(&filtered_rgba, out_w, 260, 25);
        assert!(
            cap_px_filtered[0] < 50 && cap_px_filtered[1] < 50,
            "capture-overlay must be excluded when exclude_capture_ui=true, got {cap_px_filtered:?}"
        );
        let glass_px_filtered = pixel_at(&filtered_rgba, out_w, 210, 110);
        assert!(
            glass_px_filtered[1] > 60,
            "normal frosted panel must still render when exclude_capture_ui=true, got {glass_px_filtered:?}"
        );

        // Test `evaluate_output_scanout` records telemetry and falls back cleanly while capture
        // overlay + floating windows are active.
        let caps = OutputScanoutCaps {
            output_size: Size::new(out_w as i32, out_h as i32),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
        };
        let decision = scene_host.evaluate_output_scanout(&state, &caps);
        assert_eq!(
            decision,
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::CaptureOverlay
                )
            }
        );
        assert_eq!(scene_host.scanout_stats.total_frames, 1);
        assert_eq!(scene_host.scanout_stats.composite_frames, 1);

        // Test `KylverState::process_wgpu_captures` (filtered offscreen fallback while
        // `capture-overlay` is visible): queue a cropped region screenshot covering both the
        // frosted panel and the excluded `capture-overlay` area, and verify the saved PNG has
        // exact dimensions and excludes the red `capture-overlay`!
        let dir = tempfile::tempdir().expect("tempdir");
        let png_path = dir.path().join("stage-b-crop.png");
        let _ = state
            .execute_capture_action(CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 140,
                    y: 10,
                    width: 150,
                    height: 130,
                },
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(png_path.to_string_lossy().into_owned()),
            })
            .expect("queue screenshot");

        state.process_wgpu_captures(
            &mut scene_host,
            &mut panel_host,
            Some((&target_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
            true,
        );

        let deadline = Instant::now() + Duration::from_secs(4);
        let mut saved_event = None;
        while Instant::now() < deadline {
            let events = state.capture.poll_completions();
            if let Some(ev) = events
                .into_iter()
                .find(|e| matches!(e, CaptureEventPayload::ScreenshotSaved { .. }))
            {
                saved_event = Some(ev);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(
                saved_event,
                Some(CaptureEventPayload::ScreenshotSaved {
                    width: 150,
                    height: 130,
                    ..
                })
            ),
            "expected ScreenshotSaved 150x130, got {saved_event:?}"
        );

        let img = image::open(&png_path)
            .expect("open captured PNG")
            .to_rgba8();
        assert_eq!(img.dimensions(), (150, 130));
        // Point (260, 25) in output coords maps to (120, 15) in crop (140, 10) -> must NOT be red!
        let crop_cap_px = img.get_pixel(120, 15).0;
        assert!(
            crop_cap_px[0] < 50 && crop_cap_px[3] == 255,
            "captured PNG must exclude capture-overlay and force opaque alpha, got {crop_cap_px:?}"
        );
        // Point (210, 110) in output coords maps to (70, 100) in crop -> green frosted panel!
        let crop_glass_px = img.get_pixel(70, 100).0;
        assert!(
            crop_glass_px[1] > 60 && crop_glass_px[3] == 255,
            "captured PNG must contain green frosted panel pixels, got {crop_glass_px:?}"
        );

        // Hide `capture-overlay` and verify direct zero-rerender reuse of `filtered_tex` via
        // `process_wgpu_captures`.
        for panel in state.shell.panels_mut() {
            if panel.panel_key == CAPTURE_OVERLAY_PANEL_KEY {
                panel.visible = false;
            }
        }
        let reuse_png_path = dir.path().join("stage-b-reuse.png");
        let _ = state
            .execute_capture_action(CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 150,
                    y: 70,
                    width: 90,
                    height: 60,
                },
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(reuse_png_path.to_string_lossy().into_owned()),
            })
            .expect("queue reuse screenshot");
        state.process_wgpu_captures(
            &mut scene_host,
            &mut panel_host,
            Some((
                &filtered_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
            )),
            false,
        );
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut reused_event = None;
        while Instant::now() < deadline {
            let events = state.capture.poll_completions();
            if let Some(ev) = events
                .into_iter()
                .find(|e| matches!(e, CaptureEventPayload::ScreenshotSaved { .. }))
            {
                reused_event = Some(ev);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(
                reused_event,
                Some(CaptureEventPayload::ScreenshotSaved {
                    width: 90,
                    height: 60,
                    ..
                })
            ),
            "expected direct-reuse ScreenshotSaved 90x60, got {reused_event:?}"
        );
        let reuse_img = image::open(&reuse_png_path)
            .expect("open direct-reuse PNG")
            .to_rgba8();
        assert_eq!(reuse_img.dimensions(), (90, 60));
        let reuse_px = reuse_img.get_pixel(45, 30).0;
        assert!(
            reuse_px[1] > 60 && reuse_px[3] == 255,
            "direct-reuse PNG must match green frosted panel pixels, got {reuse_px:?}"
        );
    }

    #[test]
    fn stage_b_evict_client_buffers_cleans_caches_and_scanout_reports_no_candidate_when_empty() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let id = ClientBufferId(77);
        let pixels = vec![255_u8; 4 * 4 * 4];
        let _ = scene_host
            .shm_cache
            .upload_full(
                panel_host.context(),
                id,
                4,
                4,
                16,
                ShmPixelFormat::Abgr8888,
                &pixels,
            )
            .expect("upload test shm");
        assert!(scene_host.shm_cache.contains(id));

        scene_host.evict_client_buffers(&[id]);
        assert!(!scene_host.shm_cache.contains(id));

        let display: Display<KylverState> = Display::new().expect("display");
        let state = KylverState::new(
            display.handle(),
            "kylver-scanout-empty-test".to_owned(),
            Size::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        let caps = OutputScanoutCaps {
            output_size: Size::new(640, 480),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
        };
        assert_eq!(
            scene_host.evaluate_output_scanout(&state, &caps),
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::NoCandidate,
            }
        );

        let _ = panel_host.register_panel(PanelId(1), "test-bar", 640, 30);
        scene_host
            .reset_for_gpu_lost(&mut panel_host)
            .expect("GPU reset recovery must succeed cleanly");
        assert_eq!(scene_host.scanout_stats.total_frames, 0);
    }
}
