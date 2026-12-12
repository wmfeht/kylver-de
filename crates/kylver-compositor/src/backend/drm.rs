//! Stage B bare-metal Linux TTY backend using Smithay DRM/KMS, GBM, Vulkan/`wgpu`
//! (`ScanoutSwapchain` + `StageBSceneHost`), zero-copy Direct Scanout, `libseat`, `udev`, and
//! `libinput`.
//!
//! This module is 100% safe Rust (zero `unsafe`). All Vulkan external-memory DMA-BUF scanout
//! import and explicit-sync `unsafe` operations are quarantined inside `kylver-gpu`.
//!
//! Launches directly from a Linux virtual terminal (`Ctrl+Alt+F2`), supports native monitor modes
//! and refresh rates, advertises Vulkan-driven `zwp_linux_dmabuf_v1` (with KMS `SCANOUT` tranche
//! hints) and `wp_linux_drm_syncobj_manager_v1`, bypasses 100% of GPU compositing during Direct
//! Scanout for unobstructed fullscreen clients, falls back cleanly in one frame when overlays
//! appear, supports software-Vulkan (`llvmpipe`) KMS dumb-buffer fallback, and handles
//! `Ctrl+Alt+F1..F12` VT switching, `libseat` pause/resume, and `GPU_LOST` recovery.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use kylver_core::{Action, DecorationStyle, OutputId, Rect, Size, WindowId, WindowPose};
use kylver_gpu::{
    AcquireSyncHandle, ClientBufferId, DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010,
    DRM_FORMAT_ARGB8888, DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DirectScanoutFallbackReason, DmabufPlaneDesc,
    DrmFormatModifier, DrmNodeId, ExplicitSyncPool, ExportedDmabuf, GpuError,
    HardwareCursorCandidate, HardwareCursorCaps, MAX_DMABUF_PLANES, MemfdPanelHost,
    MemfdPanelSurface, MultiPlaneScanoutDecision, OutputScanoutCaps, OutputTransform,
    OverlayBlocker, OverlayBlockerKind, OverlayPlaneAssignment, OverlayPlaneCaps,
    OverlayPromotionCandidate, PanelId, PanelTargetMode, ScanoutCandidateSurface,
    ScanoutCpuFallback, ScanoutDmabufDesc, ScanoutFormatModifier, ScanoutSwapchain,
    SceneTextureKey, VulkanHostContext, copy_packed_pixels_to_strided, encode_scanout_acquire,
    encode_scanout_release, evaluate_hardware_cursor, evaluate_multi_plane_scanout,
    fourcc_to_client_format,
};
use kylver_protocol::{
    ipc::{OutputModeSummary, OutputSummary},
    wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};
use smithay::{
    backend::{
        allocator::{
            Buffer as AllocatorBuffer, Fourcc, Modifier, Slot, Swapchain,
            dmabuf::{AsDmabuf, Dmabuf, DmabufFlags},
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, DrmSurface, NodeType, PlaneConfig,
            PlaneInfo, PlaneState,
            exporter::{ExportBuffer, ExportFramebuffer, gbm::GbmFramebufferExporter},
            gbm::{GbmFramebuffer, framebuffer_from_dmabuf},
        },
        input::{ButtonState, InputEvent, PointerButtonEvent},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::utils::{Buffer as RendererBuffer, with_renderer_surface_state},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev,
    },
    desktop::{PopupManager, WindowSurfaceType, utils::under_from_surface_tree},
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, Mode as TriggerMode, PostAction, generic::Generic,
            ping,
        },
        drm::{
            Device as BasicDrmDevice, DriverCapability,
            buffer::Buffer as DrmBuffer,
            control::{
                Device as ControlDevice, Mode, ModeTypeFlags, connector, crtc,
                dumbbuffer::DumbBuffer, framebuffer, plane,
            },
        },
        input::Libinput,
        rustix::{
            fs::{OFlags, major as dev_major, minor as dev_minor},
            io::fcntl_dupfd_cloexec,
        },
        wayland_server::{
            Display, DisplayHandle, ListeningSocket, Resource,
            backend::ObjectId,
            protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
        },
    },
    utils::{Buffer as BufferCoords, DeviceFd, IsAlive, Logical, Point, Rectangle, Transform},
    wayland::{
        compositor::{
            BufferAssignment, SurfaceAttributes, TraversalAction, with_states,
            with_surface_tree_downward,
        },
        dmabuf::get_dmabuf,
    },
    xwayland::XWaylandClientData,
};
use tracing::{debug, info, warn};

use crate::{
    CompositorConfig, SdNotifyGuard, ShellOwnershipMode, ShellSupervisor,
    autostart::AutostartRunner,
    backend::scene::{
        CURSOR_HEIGHT, CURSOR_WIDTH, OutputRenderTargetSpec, StageBRenderOptions, StageBSceneHost,
    },
    build_session_env,
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    ctm::{ColorTransformMatrix, DrmCtmController},
    cursor_theme::{CursorThemeCache, ssd_cursor_to_cursor_icon},
    dbus::DbusBridge,
    ipc::{IpcServer, resolve_control_socket_path},
    monitors::{
        MonitorConfigStore, PendingOutputChange, is_internal_connector, logical_output_size,
    },
    night_light::apply_output_color_plan,
    poll_shell_supervisor,
    session::SessionEnvSync,
    shell_protocol::{ExternalShellTrustConfig, ShellPanelRecord, classify_accepted_client},
    signals::ShutdownSignalWatcher,
    spawn_initial_command,
    ssd_input::{
        SsdCursorIcon, SsdPointerOutcome, build_ssd_window_spec_with_policy,
        route_ssd_button_press_with_policy,
    },
    state::{ClientState, KylverState},
    syncobj::{
        PendingReleaseSyncQueue, ReleaseSyncOutcome, SurfaceSyncPoints, surface_sync_points,
        take_surface_sync_points, take_surface_sync_points_from_states,
    },
    xwayland::{ManagedWindow, XWaylandHost},
};

/// Maximum number of client DMA-BUF framebuffers cached for zero-copy Direct Scanout.
const MAX_CLIENT_FB_CACHE_ENTRIES: usize = 32;

/// Number of KMS dumb buffers allocated for the software-Vulkan CPU fallback ring.
const CPU_DUMB_SLOT_COUNT: usize = 3;

/// Number of rendered frames before an idle panel's Rune `Renderer` is returned to the shared pool.
const PANEL_RENDERER_IDLE_RECLAIM_FRAMES: u64 = 120;

/// Throttled cadence for `wl_surface.frame` callbacks on inactive workspaces so hidden windows do
/// not spin at 144 Hz while still avoiding swapchain stalls in background apps.
const INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL: Duration = Duration::from_secs(1);

/// Preferred scanout FourCCs in priority order for GBM swapchain allocation.
const PREFERRED_SCANOUT_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr8888,
];

struct SelectedConnector {
    connector: connector::Handle,
    crtc: crtc::Handle,
    mode: Mode,
    available_modes: Vec<Mode>,
    name: String,
    refresh_mhz: i32,
    physical_width_mm: u32,
    physical_height_mm: u32,
}

/// Negotiated GBM swapchain pixel format and modifier list for a KMS primary plane.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScanoutFormatSelection {
    fourcc: Fourcc,
    modifiers: Vec<Modifier>,
    use_opaque: bool,
}

/// Cached client framebuffer entry for zero-copy Direct Scanout.
struct ClientFbEntry<T> {
    buffer_id: ClientBufferId,
    wl_buffer: Option<WlBuffer>,
    framebuffer: T,
    last_used_seq: u64,
}

/// Bounded cache of DRM framebuffers exported from fullscreen client DMA-BUFs for Direct Scanout.
///
/// Entries are keyed by the unified [`ClientBufferId`] owned by [`KylverState`], evicted
/// immediately when [`KylverState::take_evicted_client_buffers`] reports a destroyed `wl_buffer`,
/// pruned whenever `!wl_buffer.is_alive()`, and capped at [`MAX_CLIENT_FB_CACHE_ENTRIES`] with LRU
/// replacement.
struct ClientFramebufferCache<T = Arc<GbmFramebuffer>> {
    entries: Vec<ClientFbEntry<T>>,
    max_entries: usize,
    access_seq: u64,
}

impl<T> ClientFramebufferCache<T> {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: Vec::new(),
            max_entries: max_entries.max(1),
            access_seq: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1).max(1);
        self.access_seq
    }

    fn get(&mut self, buffer_id: ClientBufferId) -> Option<&T> {
        let seq = self.next_seq();
        let idx = self
            .entries
            .iter()
            .position(|entry| entry.buffer_id == buffer_id)?;
        self.entries[idx].last_used_seq = seq;
        Some(&self.entries[idx].framebuffer)
    }

    fn insert(&mut self, buffer_id: ClientBufferId, wl_buffer: Option<WlBuffer>, framebuffer: T) {
        let seq = self.next_seq();
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.buffer_id == buffer_id)
        {
            existing.wl_buffer = wl_buffer;
            existing.framebuffer = framebuffer;
            existing.last_used_seq = seq;
            return;
        }

        while self.entries.len() >= self.max_entries {
            if let Some((lru_idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.last_used_seq)
            {
                let _ = self.entries.swap_remove(lru_idx);
            } else {
                break;
            }
        }

        self.entries.push(ClientFbEntry {
            buffer_id,
            wl_buffer,
            framebuffer,
            last_used_seq: seq,
        });
    }

    /// Evicts entries matching any destroyed [`ClientBufferId`] in `ids`.
    fn evict(&mut self, ids: &[ClientBufferId]) {
        if ids.is_empty() || self.entries.is_empty() {
            return;
        }
        let id_set: HashSet<ClientBufferId> = ids.iter().copied().collect();
        self.entries
            .retain(|entry| !id_set.contains(&entry.buffer_id));
    }

    /// Prunes entries whose tracked `wl_buffer` is no longer alive, returning their
    /// [`ClientBufferId`]s so [`StageBSceneHost`] can also evict them immediately.
    fn prune_dead(&mut self) -> Vec<ClientBufferId> {
        let mut dead_ids = Vec::new();
        self.entries.retain(|entry| {
            if let Some(ref buf) = entry.wl_buffer
                && !buf.is_alive()
            {
                dead_ids.push(entry.buffer_id);
                return false;
            }
            true
        });
        dead_ids
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A single KMS dumb buffer + DRM framebuffer handle for the software-Vulkan CPU fallback path.
struct CpuDumbSlot {
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
    drm_fd: DrmDeviceFd,
}

impl Drop for CpuDumbSlot {
    fn drop(&mut self) {
        if let Err(err) = self.drm_fd.destroy_framebuffer(self.fb) {
            warn!(fb = ?self.fb, error = %err, "failed to destroy CPU fallback DRM framebuffer");
        }
        if let Err(err) = self.drm_fd.destroy_dumb_buffer(self.buffer) {
            warn!(error = %err, "failed to destroy CPU fallback DRM dumb buffer");
        }
    }
}

/// Lazily allocated triple-buffered KMS dumb buffer ring used only when software Vulkan
/// (`!ctx.supports_dmabuf_export()`) or driver DMA-BUF import rejection falls back to CPU readback.
struct CpuDumbRing {
    slots: Vec<CpuDumbSlot>,
    size: (u32, u32),
    cursor: usize,
}

impl CpuDumbRing {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            size: (0, 0),
            cursor: 0,
        }
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.size = (0, 0);
        self.cursor = 0;
    }

    fn ensure_allocated(
        &mut self,
        drm_fd: &DrmDeviceFd,
        width: u32,
        height: u32,
    ) -> anyhow::Result<()> {
        if self.size == (width, height) && self.slots.len() == CPU_DUMB_SLOT_COUNT {
            return Ok(());
        }
        self.clear();
        for _ in 0..CPU_DUMB_SLOT_COUNT {
            let buffer = drm_fd
                .create_dumb_buffer((width, height), Fourcc::Xrgb8888, 32)
                .context("failed to create KMS dumb buffer for CPU scanout fallback")?;
            let fb = match ControlDevice::add_framebuffer(drm_fd, &buffer, 24, 32) {
                Ok(fb) => fb,
                Err(err) => {
                    let _ = drm_fd.destroy_dumb_buffer(buffer);
                    return Err(err).context("failed to register KMS dumb framebuffer");
                }
            };
            self.slots.push(CpuDumbSlot {
                buffer,
                fb,
                drm_fd: drm_fd.clone(),
            });
        }
        self.size = (width, height);
        self.cursor = 0;
        Ok(())
    }

    fn acquire_free_slot(
        &mut self,
        busy_a: Option<usize>,
        busy_b: Option<usize>,
    ) -> Option<(usize, &mut CpuDumbSlot)> {
        let idx = select_free_dumb_slot_index(self.slots.len(), self.cursor, busy_a, busy_b)?;
        self.cursor = (idx + 1) % self.slots.len();
        self.slots.get_mut(idx).map(|slot| (idx, slot))
    }
}

/// Owned KMS dumb buffer + DRM `ARGB8888` framebuffer handle backing [`DrmHardwareCursor`].
struct CursorDumbBuffer {
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
    width: u32,
    height: u32,
    drm_fd: DrmDeviceFd,
}

impl Drop for CursorDumbBuffer {
    fn drop(&mut self) {
        if let Err(err) = self.drm_fd.destroy_framebuffer(self.fb) {
            warn!(fb = ?self.fb, error = %err, "failed to destroy hardware cursor DRM framebuffer");
        }
        if let Err(err) = self.drm_fd.destroy_dumb_buffer(self.buffer) {
            warn!(error = %err, "failed to destroy hardware cursor DRM dumb buffer");
        }
    }
}

/// Pure cursor source classification derived from [`CursorImageStatus`] and compositor state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HardwareCursorSource {
    /// Compositor default or named cursor shape using the resolved XCursor/fallback sprite.
    DefaultOrNamed {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    /// Cursor intentionally hidden (client requested `Hidden` or pointer is locked).
    Hidden,
    /// Client-provided Wayland `CursorImageStatus::Surface` with inspected bounds and hotspot.
    Surface {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
        is_argb8888: bool,
        can_upload_to_dumb: bool,
    },
}

/// Pure presentation decision returned by [`plan_hardware_cursor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HardwareCursorPlan {
    /// Present the pointer on the KMS hardware cursor plane (`DRM_PLANE_TYPE_CURSOR`).
    UseHardware {
        x: i32,
        y: i32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    /// Hide the hardware cursor plane (cursor is hidden; no software cursor is drawn).
    HideHardware,
    /// Disable any active hardware cursor plane and fall back transparently to software cursor
    /// compositing in [`StageBSceneHost`].
    FallbackSoftware,
}

/// Pure state machine tracking KMS cursor plane availability, activation, and hardware
/// attachment so atomic error fallbacks always emit a disable `PlaneState` until KMS confirms it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AtomicCursorPlaneTracker {
    available: bool,
    active: bool,
    plane_attached: bool,
}

impl AtomicCursorPlaneTracker {
    const fn is_active(self) -> bool {
        self.available && self.active
    }

    fn mark_ready(&mut self) {
        self.available = true;
        self.active = false;
    }

    fn set_active(&mut self, active: bool) {
        self.active = self.available && active;
    }

    fn disable_after_atomic_error(&mut self) {
        // Keep `plane_attached` intact so the next atomic commit emits `PlaneState { config: None }`
        // and clears the hardware cursor plane cleanly, preventing double cursors.
        self.available = false;
        self.active = false;
    }

    fn mark_atomic_commit_applied(&mut self) {
        self.plane_attached = self.is_active();
    }

    fn reset_after_pause(&mut self) {
        self.active = false;
        self.plane_attached = false;
    }
}

/// Builds the atomic KMS cursor [`PlaneState`] for `tracker` + `handle`.
///
/// Emits `Some(PlaneState { handle, config: Some(...) })` when active,
/// `Some(PlaneState { handle, config: None })` when inactive/disabled while still attached on the
/// CRTC, and `None` once confirmed detached.
fn build_atomic_cursor_plane_state(
    tracker: AtomicCursorPlaneTracker,
    handle: plane::Handle,
    fb_and_size: Option<(framebuffer::Handle, u32, u32)>,
    target_pos: (i32, i32),
    target_hotspot: (i32, i32),
) -> Option<PlaneState<'static>> {
    if tracker.is_active() {
        let (fb, width, height) = fb_and_size?;
        let w_i32 = i32::try_from(width).unwrap_or(64);
        let h_i32 = i32::try_from(height).unwrap_or(64);
        Some(PlaneState {
            handle,
            config: Some(PlaneConfig {
                src: Rectangle::from_size((f64::from(width), f64::from(height)).into()),
                dst: Rectangle::new(
                    (
                        target_pos.0.saturating_sub(target_hotspot.0),
                        target_pos.1.saturating_sub(target_hotspot.1),
                    )
                        .into(),
                    (w_i32, h_i32).into(),
                ),
                transform: Transform::Normal,
                alpha: 1.0,
                damage_clips: None,
                fb,
                fence: None,
            }),
        })
    } else if tracker.plane_attached {
        Some(PlaneState {
            handle,
            config: None,
        })
    } else {
        None
    }
}

/// Computes the cursor plane origin `(x - hotspot_x, y - hotspot_y)` shared by atomic and legacy
/// KMS cursor moves.
const fn cursor_plane_origin(pos: (i32, i32), hotspot: (i32, i32)) -> (i32, i32) {
    (
        pos.0.saturating_sub(hotspot.0),
        pos.1.saturating_sub(hotspot.1),
    )
}

/// KMS hardware cursor plane (`DRM_PLANE_TYPE_CURSOR`) controller with 100% safe double-buffered
/// `DumbBuffer` uploads, full `CursorIcon` theme support, and transparent software-cursor fallback.
struct DrmHardwareCursor {
    drm_fd: DrmDeviceFd,
    crtc: crtc::Handle,
    cursor_plane: Option<plane::Handle>,
    is_legacy: bool,
    caps: HardwareCursorCaps,
    /// Double-buffered cursor dumb buffers so every cursor shape change swaps to a fresh DRM
    /// `FB_ID` (required for atomic KMS drivers like NVIDIA to notice cursor image updates).
    storage: [Option<CursorDumbBuffer>; 2],
    active_slot: usize,
    cursor_theme: CursorThemeCache,
    uploaded_icon: Option<CursorIcon>,
    uploaded_size: (u32, u32),
    uploaded_hotspot: (i32, i32),
    tracker: AtomicCursorPlaneTracker,
    applied_legacy_hotspot: Option<(i32, i32)>,
    target_pos: (i32, i32),
    target_hotspot: (i32, i32),
}

impl DrmHardwareCursor {
    fn new(
        drm_fd: DrmDeviceFd,
        crtc: crtc::Handle,
        cursor_size: smithay::utils::Size<u32, BufferCoords>,
        cursor_plane_info: Option<&PlaneInfo>,
        is_legacy: bool,
    ) -> Self {
        let supports_argb8888 = match cursor_plane_info {
            Some(info) => {
                info.formats.iter().next().is_none()
                    || info.formats.iter().any(|fmt| fmt.code == Fourcc::Argb8888)
            }
            None => cursor_size.w > 0 && cursor_size.h > 0,
        };
        let caps = HardwareCursorCaps {
            max_width: cursor_size.w,
            max_height: cursor_size.h,
            supports_argb8888,
        };
        let mut cursor = Self {
            drm_fd,
            crtc,
            cursor_plane: cursor_plane_info.map(|info| info.handle),
            is_legacy,
            caps,
            storage: [None, None],
            active_slot: 0,
            cursor_theme: CursorThemeCache::from_env(),
            uploaded_icon: None,
            uploaded_size: (
                u32::try_from(CURSOR_WIDTH.max(1)).unwrap_or(16),
                u32::try_from(CURSOR_HEIGHT.max(1)).unwrap_or(22),
            ),
            uploaded_hotspot: (0, 0),
            tracker: AtomicCursorPlaneTracker::default(),
            applied_legacy_hotspot: None,
            target_pos: (0, 0),
            target_hotspot: (0, 0),
        };
        cursor.reinitialize();
        cursor
    }

    fn allocate_cursor_slot(&self, buf_w: u32, buf_h: u32) -> Option<CursorDumbBuffer> {
        let buffer = match self
            .drm_fd
            .create_dumb_buffer((buf_w, buf_h), Fourcc::Argb8888, 32)
        {
            Ok(buf) => buf,
            Err(err) => {
                warn!(
                    width = buf_w,
                    height = buf_h,
                    error = %err,
                    "failed to create DRM hardware cursor dumb buffer"
                );
                return None;
            }
        };
        let fb = match ControlDevice::add_framebuffer(&self.drm_fd, &buffer, 32, 32) {
            Ok(fb) => fb,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to register ARGB8888 DRM framebuffer for hardware cursor"
                );
                let _ = self.drm_fd.destroy_dumb_buffer(buffer);
                return None;
            }
        };
        Some(CursorDumbBuffer {
            buffer,
            fb,
            width: buf_w,
            height: buf_h,
            drm_fd: self.drm_fd.clone(),
        })
    }

    fn upload_named_icon(&mut self, icon: CursorIcon) -> Option<(u32, u32, i32, i32)> {
        if self.uploaded_icon == Some(icon) && self.storage[self.active_slot].is_some() {
            return Some((
                self.uploaded_size.0,
                self.uploaded_size.1,
                self.uploaded_hotspot.0,
                self.uploaded_hotspot.1,
            ));
        }

        let sprite = self.cursor_theme.get(icon).clone();
        if sprite.width > self.caps.max_width || sprite.height > self.caps.max_height {
            return None;
        }

        let target_slot =
            if self.uploaded_icon.is_some() && self.storage[1 - self.active_slot].is_some() {
                1 - self.active_slot
            } else if self.storage[self.active_slot].is_some() {
                self.active_slot
            } else {
                return None;
            };

        let slot = self.storage[target_slot].as_mut()?;
        let pitch = slot.buffer.pitch();
        let buf_w = slot.width;
        let buf_h = slot.height;
        let pack_res = match self.drm_fd.map_dumb_buffer(&mut slot.buffer) {
            Ok(mut mapping) => pack_argb8888_premul_cursor(
                &sprite.argb8888_premul,
                sprite.width,
                sprite.height,
                &mut mapping,
                buf_w,
                buf_h,
                pitch,
            ),
            Err(err) => Err(format!("map_dumb_buffer failed: {err}")),
        };
        if let Err(err) = pack_res {
            warn!(
                ?icon,
                error = %err,
                "failed to upload cursor sprite into ARGB8888 dumb buffer"
            );
            return None;
        }

        self.active_slot = target_slot;
        self.uploaded_icon = Some(icon);
        self.uploaded_size = (sprite.width, sprite.height);
        self.uploaded_hotspot = (sprite.hotspot_x, sprite.hotspot_y);
        self.applied_legacy_hotspot = None;
        Some((
            sprite.width,
            sprite.height,
            sprite.hotspot_x,
            sprite.hotspot_y,
        ))
    }

    fn reinitialize(&mut self) {
        let prev_atomic_attached = !self.is_legacy && self.tracker.plane_attached;
        self.release();
        self.tracker.plane_attached = prev_atomic_attached;

        let default_sprite = self.cursor_theme.get(CursorIcon::Default).clone();
        let default_probe = HardwareCursorCandidate {
            width: default_sprite.width,
            height: default_sprite.height,
            hotspot_x: default_sprite.hotspot_x,
            hotspot_y: default_sprite.hotspot_y,
            x: 0,
            y: 0,
            visible: true,
            is_argb8888: true,
        };
        if !evaluate_hardware_cursor(&self.caps, &default_probe) {
            debug!(
                caps = ?self.caps,
                "DRM hardware cursor plane unavailable or incompatible with default sprite; using software cursor"
            );
            self.tracker.available = false;
            return;
        }
        if !self.is_legacy && self.cursor_plane.is_none() {
            debug!(
                "atomic DRM surface exposes no DRM_PLANE_TYPE_CURSOR plane; using software cursor"
            );
            self.tracker.available = false;
            return;
        }

        let buf_w = self.caps.max_width;
        let buf_h = self.caps.max_height;
        let Some(slot0) = self.allocate_cursor_slot(buf_w, buf_h) else {
            self.tracker.available = false;
            return;
        };
        let slot1 = self.allocate_cursor_slot(buf_w, buf_h);
        self.storage = [Some(slot0), slot1];
        self.active_slot = 0;

        if self.upload_named_icon(CursorIcon::Default).is_none() {
            self.storage = [None, None];
            self.tracker.available = false;
            return;
        }
        self.tracker.mark_ready();
        self.applied_legacy_hotspot = None;
    }

    fn release(&mut self) {
        if self.is_legacy && self.tracker.plane_attached {
            let _ = legacy_clear_cursor(&self.drm_fd, self.crtc);
        }
        self.storage = [None, None];
        self.active_slot = 0;
        self.uploaded_icon = None;
        self.applied_legacy_hotspot = None;
        self.tracker.reset_after_pause();
    }

    fn is_available(&self) -> bool {
        self.tracker.available
            && self.storage[self.active_slot].is_some()
            && self.uploaded_icon.is_some()
    }

    /// Returns `true` when the KMS hardware cursor plane is actively presenting the pointer so
    /// Direct Scanout remains engaged and software cursor compositing is skipped.
    fn is_active(&self) -> bool {
        self.is_available() && self.tracker.is_active()
    }

    fn sync_for_state(&mut self, state: &KylverState, ssd_cursor: SsdCursorIcon) {
        let force_default_cursor =
            state.shell.has_visible_overlay_or_launcher() || state.core.is_overview_active();
        let pointer_locked = state.is_pointer_locked();
        let pointer_pos = (
            state.pointer_location.x.round() as i32,
            state.pointer_location.y.round() as i32,
        );
        let ssd_override_icon = (!force_default_cursor
            && ssd_cursor != SsdCursorIcon::Default
            && !pointer_obstructed_above_windows(state))
        .then(|| ssd_cursor_to_cursor_icon(ssd_cursor));

        let effective_status = if let Some(icon) = ssd_override_icon {
            CursorImageStatus::Named(icon)
        } else {
            state.cursor_status.clone()
        };

        let named_spec = if force_default_cursor {
            self.upload_named_icon(CursorIcon::Default)
        } else if !pointer_locked && let CursorImageStatus::Named(icon) = effective_status {
            self.upload_named_icon(icon)
        } else {
            None
        };

        let surface_info = match effective_status {
            CursorImageStatus::Surface(ref surface) if !force_default_cursor => {
                inspect_cursor_surface_spec(surface)
            }
            _ => None,
        };
        let source = classify_cursor_status(
            &effective_status,
            force_default_cursor,
            pointer_locked,
            named_spec,
            surface_info,
        );
        let plan = plan_hardware_cursor(&self.caps, self.is_available(), source, pointer_pos);

        match plan {
            HardwareCursorPlan::UseHardware {
                x,
                y,
                hotspot_x,
                hotspot_y,
            } => {
                self.target_pos = (x, y);
                self.target_hotspot = (hotspot_x, hotspot_y);
                self.tracker.set_active(true);
                if self.is_legacy {
                    if let Some(ref storage) = self.storage[self.active_slot] {
                        let hotspot = (hotspot_x, hotspot_y);
                        let needs_set_cursor = !self.tracker.plane_attached
                            || self.applied_legacy_hotspot != Some(hotspot);
                        let set_res = if needs_set_cursor {
                            legacy_set_cursor2(&self.drm_fd, self.crtc, &storage.buffer, hotspot)
                        } else {
                            Ok(())
                        };
                        let move_pos = cursor_plane_origin((x, y), hotspot);
                        let move_res = set_res
                            .and_then(|()| legacy_move_cursor(&self.drm_fd, self.crtc, move_pos));
                        if let Err(err) = move_res {
                            warn!(
                                error = %err,
                                "legacy DRM set_cursor/move_cursor failed; falling back to software cursor"
                            );
                            self.disable_after_error();
                        } else {
                            self.tracker.plane_attached = true;
                            self.applied_legacy_hotspot = Some(hotspot);
                        }
                    } else {
                        self.tracker.set_active(false);
                    }
                }
            }
            HardwareCursorPlan::HideHardware | HardwareCursorPlan::FallbackSoftware => {
                self.tracker.set_active(false);
                if self.is_legacy && self.tracker.plane_attached {
                    if let Err(err) = legacy_clear_cursor(&self.drm_fd, self.crtc) {
                        debug!(error = %err, "failed to clear legacy DRM hardware cursor");
                    }
                    self.tracker.plane_attached = false;
                    self.applied_legacy_hotspot = None;
                }
            }
        }
    }

    fn atomic_plane_state(&self) -> Option<PlaneState<'static>> {
        if self.is_legacy {
            return None;
        }
        let handle = self.cursor_plane?;
        let fb_and_size = self.storage[self.active_slot]
            .as_ref()
            .map(|s| (s.fb, s.width, s.height));
        build_atomic_cursor_plane_state(
            self.tracker,
            handle,
            fb_and_size,
            self.target_pos,
            self.target_hotspot,
        )
    }

    fn mark_atomic_commit_applied(&mut self) {
        if !self.is_legacy {
            self.tracker.mark_atomic_commit_applied();
        }
    }

    fn disable_after_error(&mut self) {
        if self.is_legacy {
            if self.tracker.plane_attached {
                let _ = legacy_clear_cursor(&self.drm_fd, self.crtc);
            }
            self.tracker.available = false;
            self.tracker.active = false;
            self.tracker.plane_attached = false;
            self.applied_legacy_hotspot = None;
        } else {
            // Preserve `plane_attached` so the next atomic commit explicitly disables the cursor
            // plane on the CRTC before `mark_atomic_commit_applied()` clears it.
            self.tracker.disable_after_atomic_error();
        }
    }
}

/// Cached DRM framebuffer exported from a promoted shell overlay panel's DMA-BUF.
struct CachedOverlayFb {
    target_generation: u64,
    fb: Arc<GbmFramebuffer>,
    width: u32,
    height: u32,
}

/// Active frame buffer ownership held while queued for or scanning out on the DRM CRTC.
enum PresentedFrame {
    CompositedGbm {
        _slot: Slot<GbmBuffer>,
    },
    CompositedDumb {
        slot_index: usize,
    },
    DirectScanout {
        _fb: Arc<GbmFramebuffer>,
        _overlay_fbs: Vec<Arc<GbmFramebuffer>>,
        _held_buffer: Option<RendererBuffer>,
    },
}

impl PresentedFrame {
    const fn dumb_slot_index(&self) -> Option<usize> {
        match self {
            Self::CompositedDumb { slot_index } => Some(*slot_index),
            Self::CompositedGbm { .. } | Self::DirectScanout { .. } => None,
        }
    }
}

struct DrmRuntime {
    state: KylverState,
    display_handle: DisplayHandle,
    loop_handle: LoopHandle<'static, Self>,
    session: LibSeatSession,
    libinput_context: Libinput,
    drm: DrmDevice,
    drm_fd: DrmDeviceFd,
    gbm: GbmDevice<DrmDeviceFd>,
    drm_surface: DrmSurface,
    render_node: DrmNode,
    crtc: crtc::Handle,
    output_size: Size,
    available_modes: Vec<Mode>,
    current_mode: Mode,
    primary_plane_formats: Vec<ScanoutFormatModifier>,
    overlay_plane_handles: Vec<plane::Handle>,
    overlay_plane_caps: Vec<OverlayPlaneCaps>,
    active_overlay_planes: Vec<plane::Handle>,
    hw_cursor: DrmHardwareCursor,
    ctm: DrmCtmController,
    shader_ctm: Option<ColorTransformMatrix>,
    has_ctm_color_override: bool,
    hw_ctm_failure_logged: bool,
    last_night_light_sync: Option<(OutputId, bool, u32)>,
    supports_in_fence: bool,
    scanout_config: ScanoutFormatSelection,
    gbm_swapchain: Swapchain<GbmAllocator<DrmDeviceFd>>,
    exporter: GbmFramebufferExporter<DrmDeviceFd>,
    client_fb_cache: ClientFramebufferCache<Arc<GbmFramebuffer>>,
    overlay_fb_cache: HashMap<PanelId, CachedOverlayFb>,
    cpu_dumb_ring: CpuDumbRing,
    current_frame: Option<PresentedFrame>,
    pending_frame: Option<PresentedFrame>,

    // Load-bearing drop order: `explicit_sync`, `scanout_swapchain`, `cpu_fallback`, and `scene`
    // hold Vulkan/`wgpu` resources created on `panel_host`'s `VulkanHostContext`, so they MUST be
    // declared BEFORE `panel_host` to drop before `VulkanHostContext` is torn down.
    explicit_sync: ExplicitSyncPool,
    pending_release_syncs: PendingReleaseSyncQueue,
    scanout_swapchain: ScanoutSwapchain,
    cpu_fallback: ScanoutCpuFallback,
    scene: StageBSceneHost,
    panel_host: MemfdPanelHost,
    ipc_server: Option<IpcServer>,
    dbus_bridge: DbusBridge,
    consumed_ssd_buttons: HashSet<u32>,
    last_frame_direct_scanout: bool,
    session_active: bool,
    vblank_pending: bool,
    needs_redraw: bool,
    first_frame: bool,
    last_client_frame_cb: Instant,
    last_inactive_frame_cb: Instant,
}

impl DrmRuntime {
    fn output_size_u32(&self) -> (u32, u32) {
        (
            u32::try_from(self.output_size.width.max(1)).unwrap_or(1),
            u32::try_from(self.output_size.height.max(1)).unwrap_or(1),
        )
    }
}

/// Runs the Stage B bare-metal TTY DRM/KMS compositor loop until exit (`Mod+Shift+E` or shutdown).
///
/// # Errors
/// Returns an error if `libseat`, primary GPU DRM/GBM/Vulkan initialization, connector mode
/// selection, `libinput`, or the Wayland listening socket fails.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    let signal_watcher = Arc::new(
        ShutdownSignalWatcher::new().context("failed to register POSIX shutdown signal watcher")?,
    );

    let (mut session, session_notifier) = LibSeatSession::new().context(
        "failed to open libseat session (launch from a Linux VT with seatd or systemd-logind)",
    )?;
    let seat_name = session.seat();

    let gpu_path = discover_primary_gpu(&seat_name)?;
    info!(gpu = %gpu_path.display(), seat = %seat_name, "opening primary DRM device");

    let fd = session
        .open(
            &gpu_path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .map_err(|err| {
            anyhow::anyhow!("failed to open DRM device {}: {err}", gpu_path.display())
        })?;
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));

    let primary_node = DrmNode::from_path(&gpu_path).map_err(|err| {
        anyhow::anyhow!(
            "failed to resolve DrmNode for {}: {err}",
            gpu_path.display()
        )
    })?;
    let render_node = primary_node
        .node_with_type(NodeType::Render)
        .and_then(Result::ok)
        .unwrap_or(primary_node);
    let primary_node_id = drm_node_id_from_drm_node(primary_node);

    let (mut drm, drm_notifier) =
        DrmDevice::new(drm_fd.clone(), true).context("failed to initialize Smithay DRM device")?;
    let gbm = GbmDevice::new(drm_fd.clone()).context("failed to initialize GBM device")?;

    let saved_monitors = MonitorConfigStore::load_default();
    let mut selected = pick_primary_connector(&drm)?;
    let saved_cfg = saved_monitors.get(&selected.name).cloned();
    if let Some(ref saved) = saved_cfg
        && let (Some(sw), Some(sh)) = (saved.width, saved.height)
        && let Some(matched) =
            find_matching_drm_mode(&selected.available_modes, sw, sh, saved.refresh_mhz)
    {
        selected.mode = matched;
        selected.refresh_mhz = mode_refresh_mhz(&matched);
    }
    let initial_scale_120 = saved_cfg
        .as_ref()
        .and_then(|c| c.scale_120)
        .filter(|&s| (60..=480).contains(&s))
        .unwrap_or(120);
    let initial_transform = saved_cfg
        .as_ref()
        .and_then(|c| c.transform)
        .map_or(0, |t| t % 4);
    let initial_x = saved_cfg.as_ref().and_then(|c| c.x).unwrap_or(0);
    let initial_y = saved_cfg.as_ref().and_then(|c| c.y).unwrap_or(0);
    let initial_mirror = saved_cfg.as_ref().and_then(|c| c.mirror_of.clone());
    let (mode_w, mode_h) = selected.mode.size();
    let output_size = Size::new(i32::from(mode_w), i32::from(mode_h));
    let logical_size = logical_output_size(
        u32::from(mode_w),
        u32::from(mode_h),
        initial_scale_120,
        initial_transform,
    );
    info!(
        connector = %selected.name,
        width = output_size.width,
        height = output_size.height,
        refresh_hz = f64::from(selected.refresh_mhz) / 1000.0,
        scale = f64::from(initial_scale_120) / 120.0,
        transform = initial_transform,
        "selected primary DRM output mode"
    );

    let drm_surface = drm
        .create_surface(selected.crtc, selected.mode, &[selected.connector])
        .context("failed to create DRM KMS surface")?;
    let primary_plane_formats = collect_primary_plane_formats(drm_surface.plane_info());
    let (overlay_plane_handles, overlay_plane_caps) = if drm_surface.is_legacy() {
        (Vec::new(), Vec::new())
    } else {
        extract_overlay_planes(&drm_surface.planes().overlay)
    };
    let cursor_plane_info = (!drm_surface.is_legacy())
        .then(|| drm_surface.planes().cursor.first().cloned())
        .flatten();
    let hw_cursor = DrmHardwareCursor::new(
        drm_fd.clone(),
        selected.crtc,
        drm.cursor_size(),
        cursor_plane_info.as_ref(),
        drm_surface.is_legacy(),
    );
    let supports_in_fence = query_primary_plane_in_fence_support(&drm_surface);

    let vulkan_ctx = VulkanHostContext::new_for_drm_node(Some(primary_node_id))
        .context("failed to initialize Stage B VulkanHostContext for DRM device")?;
    info!(
        adapter = %vulkan_ctx.capabilities().adapter_name,
        primary_node = ?primary_node_id,
        dmabuf_export = vulkan_ctx.supports_dmabuf_export(),
        explicit_sync = vulkan_ctx.supports_explicit_sync(),
        in_fence_fd = supports_in_fence,
        primary_plane_format_count = primary_plane_formats.len(),
        overlay_plane_count = overlay_plane_caps.len(),
        hw_cursor_available = hw_cursor.is_available(),
        hw_cursor_max = ?(hw_cursor.caps.max_width, hw_cursor.caps.max_height),
        "initialized Stage B VulkanHostContext for bare-metal DRM backend"
    );

    // Prefer zero-copy Vulkan DMA-BUF panel targets on hardware Vulkan DRM so panels can both be
    // sampled directly in `SceneCompositor` (`texture_view()`) and promoted onto KMS hardware
    // overlay planes (`exported_dmabuf()`), falling back to `InternalTexture` on software Vulkan.
    let panel_target_mode = if vulkan_ctx.supports_dmabuf_export() {
        PanelTargetMode::DmabufOrPixels
    } else {
        PanelTargetMode::InternalTexture
    };
    let panel_host = MemfdPanelHost::with_target_mode(vulkan_ctx, panel_target_mode);
    let scene = StageBSceneHost::new(panel_host.context())
        .context("failed to initialize StageBSceneHost for DRM backend")?;
    let scanout_swapchain = ScanoutSwapchain::new();
    let cpu_fallback = ScanoutCpuFallback::new();
    let explicit_sync = ExplicitSyncPool::new(panel_host.context());

    let scanout_config = negotiate_scanout_format(
        &primary_plane_formats,
        panel_host.context().drm_format_modifiers(),
        panel_host.context().supports_dmabuf_export(),
    );
    info!(
        fourcc = ?scanout_config.fourcc,
        modifier_count = scanout_config.modifiers.len(),
        use_opaque = scanout_config.use_opaque,
        "negotiated DRM/GBM scanout swapchain format"
    );

    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let gbm_swapchain = Swapchain::new(
        allocator,
        u32::from(mode_w),
        u32::from(mode_h),
        scanout_config.fourcc,
        scanout_config.modifiers.clone(),
    );
    let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(render_node));

    let mut display: Display<KylverState> = Display::new().context("failed to create Display")?;
    let listener = match config.socket_name.as_deref() {
        Some(name) => ListeningSocket::bind(name)
            .with_context(|| format!("failed to bind Wayland socket `{name}`"))?,
        None => ListeningSocket::bind_auto("wayland", 1..33)
            .context("failed to bind automatic Wayland socket")?,
    };
    let socket_name = listener
        .socket_name()
        .and_then(|s| s.to_str())
        .context("bound Wayland socket has non-UTF-8 name")?
        .to_owned();

    let theme_store = match config.user_theme_path.clone() {
        Some(path) => kylver_tokens::ThemeStore::load_from_paths(None, Some(path)),
        None => kylver_tokens::ThemeStore::load_default(),
    };
    let mut state = KylverState::new_with_config_paths(
        display.handle(),
        socket_name.clone(),
        logical_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
        theme_store,
        config.keybinds_path.clone(),
        config.settings_socket_path.clone(),
    )?;
    let available_mode_summaries: Vec<OutputModeSummary> = selected
        .available_modes
        .iter()
        .map(|m| {
            let (w, h) = m.size();
            OutputModeSummary {
                width: u32::from(w),
                height: u32::from(h),
                refresh_mhz: u32::try_from(mode_refresh_mhz(m).max(1_000)).unwrap_or(60_000),
            }
        })
        .collect();
    state.configure_primary_output(OutputSummary {
        name: selected.name.clone(),
        width: u32::from(mode_w),
        height: u32::from(mode_h),
        refresh_mhz: u32::try_from(selected.refresh_mhz.max(1_000)).unwrap_or(60_000),
        scale_120: initial_scale_120,
        focused: true,
        x: initial_x,
        y: initial_y,
        transform: initial_transform,
        physical_width_mm: selected.physical_width_mm,
        physical_height_mm: selected.physical_height_mm,
        internal: is_internal_connector(&selected.name),
        make: String::new(),
        model: String::new(),
        description: selected.name.clone(),
        mirror_of: initial_mirror,
        available_modes: available_mode_summaries,
        ..OutputSummary::default()
    });
    state.pointer_location = (
        f64::from(logical_size.width) * 0.5,
        f64::from(logical_size.height) * 0.5,
    )
        .into();

    let control_socket_path =
        resolve_control_socket_path(config.control_socket.as_deref(), &socket_name);
    let ipc_server = match IpcServer::bind(control_socket_path) {
        Ok(srv) => Some(srv),
        Err(err) => {
            warn!(error = %err, "failed to bind DRM control IPC socket; continuing without kylverctl IPC");
            None
        }
    };

    // Advertise Vulkan-driven zwp_linux_dmabuf_v1 (with KMS SCANOUT preference tranche) and
    // wp_linux_drm_syncobj_manager_v1 for zero-copy explicit-sync clients.
    let dmabuf_advertised = state.init_dmabuf_from_vulkan(
        panel_host.context().drm_format_modifiers(),
        Some(&primary_plane_formats),
        Some(render_node.dev_id()),
    );
    let syncobj_status = state.init_drm_syncobj(
        Some(drm_fd.clone()),
        panel_host.context().supports_explicit_sync(),
    );

    let mut xwayland = match XWaylandHost::start(&mut state) {
        Ok(xw) => Some(xw),
        Err(err) => {
            warn!(error = %err, "XWayland disabled; continuing with native Wayland only");
            None
        }
    };

    let mut libinput_context =
        Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| anyhow::anyhow!("failed to assign libinput seat `{seat_name}`"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

    let mut event_loop: EventLoop<DrmRuntime> =
        EventLoop::try_new().context("failed to create calloop EventLoop")?;
    let handle = event_loop.handle();

    handle
        .insert_source(session_notifier, |event, (), rt| match event {
            SessionEvent::PauseSession => {
                info!("libseat session paused; suspending libinput and DRM");
                rt.hw_cursor.release();
                rt.ctm.reset(&rt.drm, rt.crtc);
                rt.shader_ctm = None;
                rt.has_ctm_color_override = false;
                rt.last_night_light_sync = None;
                let _ = rt.state.night_light.set_hardware_ctm_active(false);
                rt.libinput_context.suspend();
                rt.drm.pause();
                rt.session_active = false;
                rt.vblank_pending = false;
                rt.last_frame_direct_scanout = false;
                rt.consumed_ssd_buttons.clear();
                rt.active_overlay_planes.clear();
                rt.overlay_fb_cache.clear();
                rt.pending_frame = None;
                rt.current_frame = None;
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
            }
            SessionEvent::ActivateSession => {
                info!("libseat session activated; resuming DRM, Vulkan swapchain, and libinput");
                if let Err(err) = rt.libinput_context.resume() {
                    warn!(?err, "failed to resume libinput");
                }
                if let Err(err) = rt.drm.activate(true) {
                    warn!(error = %err, "failed to reactivate DRM device");
                }
                if let Err(err) = rt.drm_surface.reset_state() {
                    warn!(error = %err, "failed to reset DRM surface state on VT resume");
                }
                rt.pending_frame = None;
                rt.current_frame = None;
                rt.last_frame_direct_scanout = false;
                rt.consumed_ssd_buttons.clear();
                rt.active_overlay_planes.clear();
                rt.scanout_swapchain.clear();
                rt.gbm_swapchain.reset_buffers();
                rt.client_fb_cache.clear();
                rt.overlay_fb_cache.clear();
                rt.cpu_dumb_ring.clear();
                rt.hw_cursor.reinitialize();
                rt.hw_cursor
                    .sync_for_state(&rt.state, rt.scene.ssd_hover.cursor_icon());
                let _ = rt.state.update_drm_syncobj_device(rt.drm_fd.clone());
                rt.session_active = true;
                rt.last_night_light_sync = None;
                sync_drm_night_light(rt);
                rt.vblank_pending = false;
                rt.needs_redraw = true;
                rt.first_frame = true;
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to register libseat notifier: {err}"))?;

    handle
        .insert_source(drm_notifier, |event, _meta, rt| match event {
            DrmEvent::VBlank(crtc) if crtc == rt.crtc => {
                // Promote the queued framebuffer to active scanout, releasing the previous
                // on-screen buffer back to `Swapchain` (or releasing direct-scanout client
                // `wl_buffer` + explicit-sync release point) strictly after VBlank swap.
                rt.current_frame = rt.pending_frame.take();
                rt.vblank_pending = false;
                rt.state.record_presented_frame();
                rt.state.send_visible_frame_callbacks();
                rt.last_client_frame_cb = Instant::now();
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
            }
            DrmEvent::VBlank(_) => {}
            DrmEvent::Error(err) => {
                warn!(error = %err, "DRM device error event");
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to register DRM notifier: {err}"))?;

    handle
        .insert_source(libinput_backend, |event, (), rt| {
            handle_drm_input(rt, event);
        })
        .map_err(|err| anyhow::anyhow!("failed to register libinput backend: {err}"))?;

    let listener_poll_fd = listener
        .as_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland listener poll fd")?;
    handle
        .insert_source(
            Generic::new(listener_poll_fd, Interest::READ, TriggerMode::Level),
            |_, _, _rt| Ok(PostAction::Continue),
        )
        .map_err(|err| anyhow::anyhow!("failed to register Wayland listener poll fd: {err}"))?;

    let wayland_poll_fd = display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland display poll fd")?;
    handle
        .insert_source(
            Generic::new(wayland_poll_fd, Interest::READ, TriggerMode::Level),
            |_, _, _rt| Ok(PostAction::Continue),
        )
        .map_err(|err| anyhow::anyhow!("failed to register Wayland poll fd: {err}"))?;

    if let Some(ref xw) = xwayland {
        let xwayland_poll_fd = xw.poll_fd()?;
        handle
            .insert_source(
                Generic::new(xwayland_poll_fd, Interest::READ, TriggerMode::Level),
                |_, _, _rt| Ok(PostAction::Continue),
            )
            .map_err(|err| anyhow::anyhow!("failed to register XWayland poll fd: {err}"))?;
    }

    if let Some(ref srv) = ipc_server {
        let ipc_poll_fd = srv.poll_fd()?;
        handle
            .insert_source(
                Generic::new(ipc_poll_fd, Interest::READ, TriggerMode::Level),
                |_, _, _rt| Ok(PostAction::Continue),
            )
            .map_err(|err| anyhow::anyhow!("failed to register IPC poll fd: {err}"))?;
    }

    let signal_poll_fd = signal_watcher.poll_fd()?;
    let cb_signal_watcher = Arc::clone(&signal_watcher);
    handle
        .insert_source(
            Generic::new(signal_poll_fd, Interest::READ, TriggerMode::Level),
            move |_, _, rt| {
                if let Some(sig) = cb_signal_watcher.drain_signal() {
                    info!(
                        signal = %sig,
                        "received shutdown signal; stopping DRM compositor"
                    );
                    rt.state.should_quit = true;
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to register shutdown signal source: {err}"))?;

    let (dbus_ping, dbus_ping_source) =
        ping::make_ping().context("failed to create D-Bus wakeup ping")?;
    handle
        .insert_source(dbus_ping_source, |(), (), _rt| {})
        .map_err(|err| anyhow::anyhow!("failed to register D-Bus wakeup ping: {err}"))?;
    let dbus_bridge = DbusBridge::try_start_with_waker(
        &state,
        Some(Arc::new(move || {
            dbus_ping.ping();
        })),
    );

    let external_trust = (config.shell_ownership == ShellOwnershipMode::ExternalSystemd)
        .then(|| ExternalShellTrustConfig::for_current_user(config.shell_binary.as_deref()));

    let session_env = build_session_env(
        &socket_name,
        ipc_server.as_ref().map(IpcServer::socket_path),
        config.enable_keyring,
    );
    let session_env_pairs = session_env.as_pairs();
    let session_env_sync = SessionEnvSync::new();
    let session_env_published = if !state.headless_mode {
        let report = session_env_sync.publish_startup(&session_env);
        debug!(
            systemd_updated = report.systemd_updated,
            dbus_updated = report.dbus_updated,
            "published compositor startup session environment"
        );
        report.systemd_updated
    } else {
        false
    };

    let mut shell_supervisor =
        ShellSupervisor::with_defaults(config.shell_ownership, config.shell_binary.clone());
    state.sync_shell_supervisor_telemetry(
        shell_supervisor.mode(),
        shell_supervisor.status(),
        shell_supervisor.restart_count(),
    );

    if let Some(path) = config.ready_file.as_deref()
        && let Err(err) = crate::write_ready_file(path, &socket_name)
    {
        if let Some(ref mut xw) = xwayland {
            xw.shutdown(&mut state);
        }
        drop(ipc_server);
        drop(listener);
        drop(event_loop);
        if session_env_published {
            let _ = session_env_sync.unset_session_env();
        }
        drop(signal_watcher);
        return Err(err);
    }

    let ctm = DrmCtmController::probe(&drm, selected.crtc);

    let sd_notify =
        SdNotifyGuard::notify_ready(&format!("kylver DRM compositor listening on {socket_name}"));

    shell_supervisor.start_initial(
        &display.handle(),
        &socket_name,
        &session_env_pairs,
        Instant::now(),
    );
    state.sync_shell_supervisor_telemetry(
        shell_supervisor.mode(),
        shell_supervisor.status(),
        shell_supervisor.restart_count(),
    );

    info!(
        wayland_display = %socket_name,
        control_socket = ?ipc_server.as_ref().map(IpcServer::socket_path),
        shell_ownership = shell_supervisor.mode().as_str(),
        connector = %selected.name,
        width = output_size.width,
        height = output_size.height,
        dmabuf_advertised,
        hw_ctm = ctm.supported(),
        ?syncobj_status,
        active_layout = %state.layout_registry.active_id(),
        luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
        workflows = ?state.workflow_registry.loaded_ids(),
        "kylver Stage B Vulkan DRM compositor started (Ctrl+Alt+F1..F12: switch VT, Mod+Return: terminal, Mod+1..5: workspaces, Mod+W: close, Mod+Shift+E: quit)"
    );
    spawn_initial_command(&config.spawn_command, &session_env);

    if config.enable_autostart && !state.headless_mode {
        let systemd_autostart_active = session_env_sync.is_systemd_autostart_active();
        let report =
            AutostartRunner::launch_if_not_systemd_managed(&session_env, systemd_autostart_active);
        debug!(
            skipped_systemd = report.skipped_systemd,
            launched = report.launched_immediate.len(),
            delayed = report.scheduled_delayed.len(),
            failed = report.failed.len(),
            "completed XDG autostart evaluation"
        );
    }

    let mut rt = DrmRuntime {
        state,
        display_handle: display.handle(),
        loop_handle: handle.clone(),
        session,
        libinput_context,
        drm,
        drm_fd,
        gbm,
        drm_surface,
        render_node,
        crtc: selected.crtc,
        output_size,
        available_modes: selected.available_modes,
        current_mode: selected.mode,
        primary_plane_formats,
        overlay_plane_handles,
        overlay_plane_caps,
        active_overlay_planes: Vec::new(),
        hw_cursor,
        ctm,
        shader_ctm: None,
        has_ctm_color_override: false,
        hw_ctm_failure_logged: false,
        last_night_light_sync: None,
        supports_in_fence,
        scanout_config,
        gbm_swapchain,
        exporter,
        client_fb_cache: ClientFramebufferCache::new(MAX_CLIENT_FB_CACHE_ENTRIES),
        overlay_fb_cache: HashMap::new(),
        cpu_dumb_ring: CpuDumbRing::new(),
        current_frame: None,
        pending_frame: None,
        explicit_sync,
        pending_release_syncs: PendingReleaseSyncQueue::new(),
        scanout_swapchain,
        cpu_fallback,
        scene,
        panel_host,
        ipc_server,
        dbus_bridge,
        consumed_ssd_buttons: HashSet::new(),
        last_frame_direct_scanout: false,
        session_active: true,
        vblank_pending: false,
        needs_redraw: true,
        first_frame: true,
        last_client_frame_cb: Instant::now(),
        last_inactive_frame_cb: Instant::now(),
    };
    rt.hw_cursor
        .sync_for_state(&rt.state, rt.scene.ssd_hover.cursor_icon());
    sync_drm_night_light(&mut rt);

    let mut clients = Vec::new();
    let mut animating = false;

    if let Some(sig) = signal_watcher.drain_signal() {
        info!(
            signal = %sig,
            "received shutdown signal during startup; stopping DRM compositor"
        );
        rt.state.should_quit = true;
    }

    let loop_result: anyhow::Result<()> = (|| {
        while !rt.state.should_quit {
            let pending_panel_work = rt.state.shell.has_pending_commits()
                && (!rt.last_frame_direct_scanout || !rt.active_overlay_planes.is_empty());
            let has_render_work = rt.needs_redraw
                || animating
                || rt.scene.has_active_crossfades()
                || rt.scene.has_active_wallpaper_animation()
                || pending_panel_work
                || rt.state.rune_surfaces.has_pending_commits()
                || rt.state.capture.has_work_due()
                || rt.scene.capture_readback.in_flight_count() > 0
                || rt.first_frame;
            let has_async_wait = rt.state.shell.any_wants_next_frame()
                || rt.state.rune_surfaces.any_wants_next_frame()
                || rt.ipc_server.as_ref().is_some_and(IpcServer::has_active_io)
                || !rt.pending_release_syncs.is_empty();
            let base_timeout = if !rt.session_active {
                Duration::from_millis(500)
            } else if has_render_work && !rt.vblank_pending {
                Duration::ZERO
            } else if has_async_wait {
                Duration::from_millis(16)
            } else if has_render_work || rt.vblank_pending {
                Duration::from_millis(32)
            } else {
                Duration::from_millis(250)
            };
            let mut wait_timeout = if rt.session_active {
                match rt.state.capture.next_recording_wait() {
                    Some(rec_wait) => base_timeout.min(rec_wait),
                    None => base_timeout,
                }
            } else {
                base_timeout
            };
            if rt.session_active && !rt.vblank_pending {
                if rt.state.has_visible_pending_frame_callbacks() {
                    let refresh_mhz = rt
                        .state
                        .primary_output_info()
                        .map_or(60_000, |info| info.refresh_mhz);
                    let interval = drm_frame_interval(refresh_mhz);
                    let remaining = interval.saturating_sub(rt.last_client_frame_cb.elapsed());
                    wait_timeout = wait_timeout.min(remaining);
                } else if rt.state.has_inactive_pending_frame_callbacks() {
                    let remaining = INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL
                        .saturating_sub(rt.last_inactive_frame_cb.elapsed());
                    wait_timeout = wait_timeout.min(remaining);
                }
            }
            let now = Instant::now();
            if let Some(shell_wait) = shell_supervisor.next_wakeup(now) {
                wait_timeout = wait_timeout.min(shell_wait);
            }
            if let Some(xw_wait) = xwayland.as_ref().and_then(|xw| xw.next_wakeup(now)) {
                wait_timeout = wait_timeout.min(xw_wait);
            }
            if let Some(nl_wait) = rt.state.night_light.next_wakeup(now) {
                wait_timeout = wait_timeout.min(nl_wait);
            }

            event_loop
                .dispatch(Some(wait_timeout), &mut rt)
                .context("DRM calloop dispatch failed")?;

            if rt.state.should_quit {
                break;
            }

            while let Some(stream) = listener.accept().context("Wayland socket accept failed")? {
                let client_state = classify_accepted_client(
                    &stream,
                    config.shell_ownership,
                    external_trust.as_ref(),
                );
                match display
                    .handle()
                    .insert_client(stream, Arc::new(client_state))
                {
                    Ok(client) => clients.push(client),
                    Err(err) => warn!(error = %err, "failed to insert Wayland client"),
                }
            }

            display
                .dispatch_clients(&mut rt.state)
                .context("Wayland client dispatch failed")?;
            register_pending_syncobj_sources(&mut rt);
            if rt.state.take_inactive_sync_commit() {
                signal_inactive_workspace_explicit_sync_points(&rt.state);
            }

            if let Some(ref mut xw) = xwayland {
                xw.dispatch(&mut rt.state);
            }

            if let Some(ref mut srv) = rt.ipc_server
                && srv.poll(&mut rt.state)
            {
                rt.needs_redraw = true;
            }

            if poll_shell_supervisor(
                &mut shell_supervisor,
                &display.handle(),
                &mut rt.state,
                &socket_name,
                &session_env_pairs,
                true,
            ) {
                rt.needs_redraw = true;
            }

            if rt.dbus_bridge.poll(&mut rt.state) {
                rt.needs_redraw = true;
            }

            rt.state.poll_plugin_reloads();
            let _ = rt.state.poll_capture_completions();
            if rt.state.tick_night_light() {
                rt.needs_redraw = true;
            }
            if rt.session_active {
                sync_drm_night_light(&mut rt);
            }
            if !rt.pending_release_syncs.is_empty() {
                let _ = rt.pending_release_syncs.poll_completed();
            }

            if let Some(change) = rt.state.take_pending_output_change() {
                apply_drm_output_change(&mut rt, &change);
            }

            if rt.state.take_needs_redraw() {
                rt.needs_redraw = true;
            }

            if rt.session_active && !rt.vblank_pending {
                animating = rt.state.tick_animations();
                if rt.state.take_needs_redraw() {
                    rt.needs_redraw = true;
                }

                let pending_panel_render = rt.state.shell.has_pending_commits()
                    && (!rt.last_frame_direct_scanout || !rt.active_overlay_planes.is_empty());
                let deco_updated = rt.scene.sync_window_decorations(
                    rt.panel_host.context(),
                    rt.panel_host.context_generation(),
                    &mut rt.state,
                );
                let wallpaper_updated = rt.scene.sync_wallpaper(&rt.state);
                let should_render = rt.needs_redraw
                    || animating
                    || pending_panel_render
                    || deco_updated
                    || wallpaper_updated
                    || rt.state.rune_surfaces.has_pending_commits()
                    || rt.scene.has_active_crossfades()
                    || rt.first_frame;

                if should_render {
                    render_drm_frame(&mut rt);
                    rt.panel_host.advance_frame();
                    let _ = rt
                        .panel_host
                        .reclaim_idle_renderers(PANEL_RENDERER_IDLE_RECLAIM_FRAMES);
                } else if rt.state.capture.has_work_due()
                    || rt.scene.capture_readback.in_flight_count() > 0
                {
                    rt.state.process_wgpu_captures(
                        &mut rt.scene,
                        &mut rt.panel_host,
                        None,
                        !rt.hw_cursor.is_active(),
                    );
                }

                // If no DRM pageflip was queued (e.g. empty damage or render error), release any
                // deferred panel/rune-surface `frame_done` acknowledgements immediately and pace
                // pending visible Wayland client `wl_surface.frame` callbacks to monitor refresh so
                // empty-damage commits never stall client animations.
                if !rt.vblank_pending {
                    rt.state.shell.flush_frame_dones();
                    rt.state.rune_surfaces.flush_frame_dones();
                    let refresh_mhz = rt
                        .state
                        .primary_output_info()
                        .map_or(60_000, |info| info.refresh_mhz);
                    if rt.state.has_visible_pending_frame_callbacks()
                        && rt.last_client_frame_cb.elapsed() >= drm_frame_interval(refresh_mhz)
                    {
                        rt.state.send_visible_frame_callbacks();
                        rt.last_client_frame_cb = Instant::now();
                    }
                }
                if rt.state.has_inactive_pending_frame_callbacks()
                    && rt.last_inactive_frame_cb.elapsed()
                        >= INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL
                {
                    signal_inactive_workspace_explicit_sync_points(&rt.state);
                    rt.state.send_inactive_frame_callbacks();
                    rt.last_inactive_frame_cb = Instant::now();
                }
            } else if !rt.session_active {
                // While switched away to another VT, never leave `kylver-shell` or explicit-sync
                // Wayland clients blocked on pending commits or release timeline points.
                signal_all_surface_explicit_sync_points(&rt.state);
                rt.state.ack_headless_shell_frames();
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
            }

            display
                .flush_clients()
                .context("Wayland client flush failed")?;
        }
        Ok(())
    })();

    // Deterministic teardown sequence:
    // 1. Stop XWayland first (suppresses automatic restarts during shutdown).
    if let Some(ref mut xw) = xwayland {
        xw.shutdown(&mut rt.state);
    }
    // 2. Gracefully stop any compositor-owned kylver-shell child process.
    shell_supervisor.shutdown(Duration::from_secs(2));
    // 3. Reset hardware CTM and signal any pending explicit-sync release timelines.
    rt.ctm.reset(&rt.drm, rt.crtc);
    rt.pending_release_syncs.signal_all_and_clear();
    // 4. Drop control IPC server (flushes pending responses & removes socket) and Wayland listener.
    drop(rt.ipc_server.take());
    drop(listener);
    // 5. Unset exported systemd user session environment keys if published on startup.
    if session_env_published {
        let _ = session_env_sync.unset_session_env();
    }
    // 6. Emit STOPPING=1 via SdNotifyGuard drop.
    drop(sd_notify);
    drop(event_loop);
    drop(signal_watcher);

    info!(wayland_display = %socket_name, "kylver Stage B DRM compositor exited");
    loop_result
}

fn handle_drm_input(rt: &mut DrmRuntime, event: InputEvent<LibinputInputBackend>) {
    const BTN_LEFT: u32 = 0x110;

    if let InputEvent::PointerButton { ref event } = event {
        let button = event.button_code();
        let btn_state = event.state();

        if btn_state == ButtonState::Released && rt.consumed_ssd_buttons.remove(&button) {
            if rt.state.core.active_grab().is_some() {
                rt.state.dispatch(Action::EndGrab);
            }
            let _ = rt.scene.ssd_hover.update_from_pointer(
                &rt.state,
                rt.state.pointer_location.x as f32,
                rt.state.pointer_location.y as f32,
            );
            rt.needs_redraw = true;
            return;
        }

        let mod_held = rt.state.modifiers.alt || rt.state.modifiers.logo;
        if btn_state == ButtonState::Pressed
            && !mod_held
            && rt.state.core.active_grab().is_none()
            && !rt.state.pointer.is_grabbed()
            && !pointer_obstructed_above_windows(&rt.state)
        {
            let px = rt.state.pointer_location.x as f32;
            let py = rt.state.pointer_location.y as f32;
            let is_left = button == BTN_LEFT;
            if let SsdPointerOutcome::HandledAction {
                window_id,
                action,
                close_window,
                ..
            } = route_ssd_button_press_with_policy(
                &rt.state,
                px,
                py,
                is_left,
                rt.scene.ssd_negotiation(),
            ) {
                rt.consumed_ssd_buttons.insert(button);
                if close_window {
                    let _ = rt.state.close_window(window_id);
                } else if let Some(act) = action {
                    rt.state.dispatch(act);
                }
                let _ = rt.scene.ssd_hover.update_from_pointer(&rt.state, px, py);
                rt.needs_redraw = true;
                return;
            }
        }
    }

    rt.state.handle_input_event::<LibinputInputBackend>(event);
    let _ = rt.scene.ssd_hover.update_from_pointer(
        &rt.state,
        rt.state.pointer_location.x as f32,
        rt.state.pointer_location.y as f32,
    );
    rt.hw_cursor
        .sync_for_state(&rt.state, rt.scene.ssd_hover.cursor_icon());
    if let Some(vt) = rt.state.take_pending_vt_switch() {
        info!(vt, "switching virtual terminal via libseat");
        if let Err(err) = rt.session.change_vt(vt) {
            warn!(vt, error = %err, "failed to switch virtual terminal");
        }
    }
    rt.needs_redraw = true;
}

fn drm_frame_interval(refresh_mhz: u32) -> Duration {
    let hz_milli = u64::from(refresh_mhz.max(1_000));
    Duration::from_micros((1_000_000_000 / hz_milli).max(1_000))
}

fn register_pending_syncobj_sources(rt: &mut DrmRuntime) {
    let sources = rt.state.take_pending_syncobj_sources();
    for (client, source) in sources {
        let handle = rt.loop_handle.clone();
        if let Err(err) = handle.insert_source(source, move |(), &mut (), rt| {
            let dh = rt.display_handle.clone();
            if let Some(client_state) = client.get_data::<ClientState>() {
                client_state
                    .compositor_state
                    .blocker_cleared(&mut rt.state, &dh);
            } else if let Some(xw_state) = client.get_data::<XWaylandClientData>() {
                xw_state
                    .compositor_state
                    .blocker_cleared(&mut rt.state, &dh);
            }
            register_pending_syncobj_sources(rt);
            Ok(())
        }) {
            warn!(error = %err, "failed to insert DRM syncobj blocker source into calloop");
        }
    }
}

fn sync_drm_night_light(rt: &mut DrmRuntime) {
    let resumed = !rt
        .state
        .gamma_control
        .take_night_light_resume_needed()
        .is_empty();
    let output_id = rt
        .state
        .primary_output()
        .map_or_else(|| rt.state.core.focused_output(), |o| o.id);
    let gamma_owner_active = rt.state.gamma_control.has_active_lut(output_id);
    let kelvin = rt.state.night_light.effective_kelvin();
    let sync_key = (output_id, gamma_owner_active, kelvin);
    if !resumed && rt.last_night_light_sync == Some(sync_key) {
        return;
    }
    rt.last_night_light_sync = Some(sync_key);
    let applied = apply_output_color_plan(
        &rt.drm,
        rt.crtc,
        &mut rt.ctm,
        output_id,
        gamma_owner_active,
        kelvin,
        &mut rt.hw_ctm_failure_logged,
    );
    let prev_shader = rt.shader_ctm;
    let prev_override = rt.has_ctm_color_override;
    rt.shader_ctm = applied.plan.shader_ctm;
    rt.has_ctm_color_override = applied.plan.has_ctm_color_override;
    if resumed || rt.shader_ctm != prev_shader || rt.has_ctm_color_override != prev_override {
        rt.needs_redraw = true;
    }
    if rt
        .state
        .night_light
        .set_hardware_ctm_active(applied.hardware_ctm_active)
    {
        rt.state.push_shell_state_snapshot();
    }
}

fn render_drm_frame(rt: &mut DrmRuntime) {
    if rt.panel_host.gpu_lost() {
        recover_drm_gpu_lost(rt);
    }

    // 1. Reclaim completed explicit sync handles, poll pending release sync watchers, signal any
    //    un-composited explicit-sync release points on inactive-workspace windows (which still
    //    receive frame callbacks), and drain evicted client buffer IDs before planning the frame.
    let _ = rt.explicit_sync.reclaim_completed(rt.panel_host.context());
    let _ = rt.pending_release_syncs.poll_completed();
    signal_inactive_workspace_explicit_sync_points(&rt.state);

    let evicted = rt.state.take_evicted_client_buffers();
    rt.scene.evict_client_buffers(&evicted);
    rt.client_fb_cache.evict(&evicted);
    let dead_ids = rt.client_fb_cache.prune_dead();
    rt.scene.evict_client_buffers(&dead_ids);

    // 2. Drain removed shell/rune panels even during Direct Scanout so destroyed overlay panels
    //    release their Vulkan targets, bind groups, and cached DRM framebuffers immediately, then
    //    sync hardware cursor plane policy before evaluating Direct Scanout.
    for removed_id in rt
        .state
        .shell
        .take_removed_panel_ids()
        .into_iter()
        .chain(rt.state.rune_surfaces.take_removed_panel_ids())
    {
        let _ = rt.panel_host.unregister_panel(removed_id);
        let _ = rt
            .scene
            .compositor
            .evict_texture(SceneTextureKey::ShellPanel(removed_id));
        rt.overlay_fb_cache.remove(&removed_id);
    }
    rt.hw_cursor
        .sync_for_state(&rt.state, rt.scene.ssd_hover.cursor_icon());
    rt.overlay_fb_cache
        .retain(|panel_id, _| rt.panel_host.panel(*panel_id).is_some());

    // 3. Evaluate zero-copy Direct Scanout & multi-plane KMS overlay eligibility.
    //    Fast-path skip full evaluation and `primary_plane_formats` cloning when no active window
    //    covers the full output (e.g. standard multi-window tiled desktops).
    let decision = if has_potential_direct_scanout_candidate(&rt.state, rt.output_size) {
        let caps = OutputScanoutCaps {
            output_size: rt.output_size,
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: rt.primary_plane_formats.clone(),
            supports_explicit_sync: rt.supports_in_fence && rt.explicit_sync.is_explicit(),
            has_hardware_cursor: rt.hw_cursor.is_active(),
            has_ctm_color_override: rt.has_ctm_color_override,
        };
        evaluate_drm_multi_plane_scanout(
            &rt.state,
            &rt.scene,
            &rt.panel_host,
            &caps,
            &rt.overlay_plane_caps,
        )
    } else {
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::NotFullscreen,
        }
    };
    rt.scene.scanout_stats.record_multi_plane(&decision);

    // 4. Direct Scanout Fast Path (0 wgpu composite passes, 0 blur passes).
    if let MultiPlaneScanoutDecision::DirectScanout {
        window_id,
        buffer_id,
        format,
        overlays,
    } = decision
    {
        match try_direct_scanout_frame(rt, window_id, ClientBufferId(buffer_id), format, &overlays)
        {
            Ok(()) => {
                rt.last_frame_direct_scanout = true;
                return;
            }
            Err(fallback_reason) => {
                rt.scene.scanout_stats.record_fallback(fallback_reason);
            }
        }
    }

    // Either Direct Scanout was not eligible or the fast path fell back at runtime; ensure shell
    // panel updates are never suppressed on composited frames.
    rt.last_frame_direct_scanout = false;

    // 5. Composited Path: single-pass Vulkan/wgpu render into pre-imported GBM ScanoutSlot (with
    //    transparent CPU dumb-buffer fallback on software Vulkan).
    if rt.panel_host.context().supports_dmabuf_export() {
        match render_composited_dmabuf_frame(rt) {
            Ok(()) => return,
            Err(CompositedFrameError::DeviceLost) => {
                recover_drm_gpu_lost(rt);
                return;
            }
            Err(CompositedFrameError::FallbackToCpu(reason)) => {
                warn!(
                    reason = %reason,
                    "DMA-BUF scanout slot path unavailable; falling back to CPU dumb-buffer scanout"
                );
            }
            Err(CompositedFrameError::RetryLater(reason)) => {
                warn!(reason = %reason, "failed to render composited DRM DMA-BUF frame");
                rt.needs_redraw = false;
                return;
            }
        }
    }

    if let Err(err) = render_composited_cpu_fallback_frame(rt) {
        if matches!(err, GpuError::DeviceLost) {
            recover_drm_gpu_lost(rt);
        } else {
            warn!(error = %err, "failed to render DRM CPU-fallback frame");
            rt.needs_redraw = false;
        }
    }
}

enum CompositedFrameError {
    DeviceLost,
    FallbackToCpu(String),
    RetryLater(String),
}

fn try_direct_scanout_frame(
    rt: &mut DrmRuntime,
    window_id: WindowId,
    buffer_id: ClientBufferId,
    format: ScanoutFormatModifier,
    overlays: &[OverlayPlaneAssignment],
) -> Result<(), DirectScanoutFallbackReason> {
    if !overlays.is_empty() && rt.drm_surface.is_legacy() {
        return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
            OverlayBlockerKind::HudOrOsd,
        ));
    }

    let Some(wl_surface) = rt
        .state
        .windows
        .get(&window_id)
        .and_then(|w| w.wl_surface())
    else {
        return Err(DirectScanoutFallbackReason::NoCandidate);
    };
    let Some((wl_buffer, held_buffer)) = extract_committed_wayland_buffer(&wl_surface) else {
        return Err(DirectScanoutFallbackReason::NoCandidate);
    };
    if get_dmabuf(&wl_buffer).is_err() {
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }

    // Export or reuse the DRM framebuffer handle for this client DMA-BUF.
    let fb = if let Some(cached) = rt.client_fb_cache.get(buffer_id) {
        Arc::clone(cached)
    } else {
        let export_buf = ExportBuffer::Wayland(&wl_buffer);
        let exported = rt
            .exporter
            .add_framebuffer(&rt.drm_fd, export_buf, false)
            .ok()
            .flatten()
            .or_else(|| {
                rt.exporter
                    .add_framebuffer(&rt.drm_fd, ExportBuffer::Wayland(&wl_buffer), true)
                    .ok()
                    .flatten()
            });
        let Some(gbm_fb) = exported else {
            debug!(
                ?window_id,
                ?buffer_id,
                fourcc = format_args!("{:#010x}", format.fourcc),
                modifier = format_args!("{:#x}", format.modifier),
                "Direct Scanout client framebuffer export failed; falling back to compositing"
            );
            return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
        };
        let fb_arc = Arc::new(gbm_fb);
        rt.client_fb_cache
            .insert(buffer_id, Some(wl_buffer), Arc::clone(&fb_arc));
        fb_arc
    };

    // Export optional explicit-sync acquire `IN_FENCE_FD` for atomic KMS.
    let sync_points = surface_sync_points(&wl_surface);
    let acquire_fence = if sync_points.acquire_point.is_some() {
        if !rt.supports_in_fence {
            debug!(
                ?window_id,
                "Direct Scanout client attached acquire sync point without atomic IN_FENCE_FD; falling back to compositing"
            );
            return Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable);
        }
        match sync_points.export_acquire_sync_file() {
            Ok(fd) => fd,
            Err(err) => {
                debug!(
                    ?window_id,
                    error = %err,
                    "Direct Scanout acquire sync_file export failed; falling back to compositing"
                );
                return Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable);
            }
        }
    } else {
        None
    };

    // Prepare promoted hardware KMS overlay planes (if any). Any failure cleanly falls back to the
    // single-pass `wgpu` Composited Path on this exact frame.
    let mut held_overlay_fbs: Vec<Arc<GbmFramebuffer>> = Vec::with_capacity(overlays.len());
    let mut assigned_overlay_handles: Vec<plane::Handle> = Vec::with_capacity(overlays.len());
    let mut overlay_plane_configs: Vec<(plane::Handle, PlaneConfig<'static>)> =
        Vec::with_capacity(overlays.len());

    for assignment in overlays {
        let panel_id = PanelId(assignment.panel_id);
        let Some(&overlay_handle) = rt.overlay_plane_handles.get(assignment.plane_index) else {
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        };

        // Synchronize panel registration/resize/ring attachment and ingest any pending commit on
        // the promoted overlay panel without losing `pending_commit` if ingest fails before
        // same-frame composited fallback.
        let panel_sync = rt.state.shell.panel_mut(panel_id).map(|rec| {
            (
                rec.panel_key.clone(),
                rec.geometry.width.max(1),
                rec.geometry.height.max(1),
                rec.pending_ring.take(),
                rec.pending_commit,
            )
        });
        let Some((panel_key, width, height, pending_ring, pending_commit)) = panel_sync else {
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        };

        if rt.panel_host.panel(panel_id).is_none()
            && let Err(err) = rt
                .panel_host
                .register_panel(panel_id, panel_key, width, height)
        {
            debug!(
                ?panel_id,
                error = %err,
                "promoted overlay panel registration failed; falling back to compositing"
            );
            if let Some(ring) = pending_ring
                && let Some(rec) = rt.state.shell.panel_mut(panel_id)
            {
                rec.pending_ring = Some(ring);
            }
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        }

        if let Some(surface) = rt.panel_host.panel(panel_id)
            && (surface.width() != width || surface.height() != height)
        {
            if let Err(err) = rt.panel_host.resize(panel_id, width, height) {
                debug!(
                    ?panel_id,
                    width,
                    height,
                    error = %err,
                    "promoted overlay panel resize failed; falling back to compositing"
                );
                if let Some(ring) = pending_ring
                    && let Some(rec) = rt.state.shell.panel_mut(panel_id)
                {
                    rec.pending_ring = Some(ring);
                }
                return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::HudOrOsd,
                ));
            }
            rt.overlay_fb_cache.remove(&panel_id);
        }

        if let Some(ring) = pending_ring
            && let Err(err) = rt.panel_host.attach_ring(panel_id, ring)
        {
            debug!(
                ?panel_id,
                error = %err,
                "promoted overlay panel ring attach failed; falling back to compositing"
            );
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        }

        if let Some(commit) = pending_commit {
            if let Err(err) = rt.panel_host.ingest_commit(panel_id, &commit) {
                debug!(
                    ?panel_id,
                    error = %err,
                    "promoted overlay panel commit ingest failed; falling back to compositing"
                );
                return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::HudOrOsd,
                ));
            }
            if let Some(rec) = rt.state.shell.panel_mut(panel_id) {
                rec.pending_commit = None;
                rec.last_frame_seq = Some(commit.frame_seq);
            }
            rt.state
                .shell
                .queue_frame_done(panel_id, commit.slot_idx, commit.frame_seq);
        }

        let Some((overlay_fb, src_w, src_h)) = ensure_panel_overlay_framebuffer(
            &rt.drm_fd,
            &rt.gbm,
            rt.render_node,
            &rt.panel_host,
            &mut rt.overlay_fb_cache,
            panel_id,
        ) else {
            debug!(
                ?panel_id,
                plane_index = assignment.plane_index,
                "overlay panel DMA-BUF framebuffer export failed; falling back to compositing"
            );
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        };

        let Some(dst_rect) = rect_to_physical_i32(assignment.dst_rect) else {
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        };
        let overlay_fb_handle: framebuffer::Handle = *overlay_fb.as_ref().as_ref();
        held_overlay_fbs.push(overlay_fb);
        assigned_overlay_handles.push(overlay_handle);
        overlay_plane_configs.push((
            overlay_handle,
            PlaneConfig {
                src: Rectangle::from_size((f64::from(src_w), f64::from(src_h)).into()),
                dst: dst_rect,
                transform: Transform::Normal,
                alpha: 1.0,
                damage_clips: None,
                fb: overlay_fb_handle,
                fence: None,
            },
        ));
    }

    let fb_handle: framebuffer::Handle = *fb.as_ref().as_ref();
    let cursor_was_active = rt.hw_cursor.is_active();
    let queue_res = queue_direct_scanout_planes(
        &rt.drm_surface,
        rt.output_size_u32(),
        fb_handle,
        acquire_fence.as_ref().map(AsFd::as_fd),
        overlay_plane_configs,
        &rt.active_overlay_planes,
        &assigned_overlay_handles,
        rt.hw_cursor.atomic_plane_state(),
        rt.first_frame,
    );
    if let Err(err) = queue_res {
        debug!(
            ?window_id,
            fb = ?fb_handle,
            overlay_count = overlays.len(),
            error = %err,
            "Direct Scanout DRM queue failed; falling back to compositing on same frame"
        );
        if overlays.is_empty() && cursor_was_active {
            rt.hw_cursor.disable_after_error();
            return Err(DirectScanoutFallbackReason::SoftwareCursorActive);
        }
        if !overlays.is_empty() {
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        }
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }

    // Consume the snapshotted sync points now that Direct Scanout succeeded so they are never
    // re-waited on a future composited frame.
    let _ = take_surface_sync_points(&wl_surface);

    rt.active_overlay_planes = assigned_overlay_handles;
    rt.hw_cursor.mark_atomic_commit_applied();
    rt.pending_frame = Some(PresentedFrame::DirectScanout {
        _fb: fb,
        _overlay_fbs: held_overlay_fbs,
        _held_buffer: held_buffer,
    });
    rt.vblank_pending = true;
    rt.first_frame = false;
    rt.needs_redraw = false;
    Ok(())
}

fn render_composited_dmabuf_frame(rt: &mut DrmRuntime) -> Result<(), CompositedFrameError> {
    let slot = rt
        .gbm_swapchain
        .acquire()
        .map_err(|err| {
            CompositedFrameError::FallbackToCpu(format!("GBM swapchain acquire failed: {err}"))
        })?
        .ok_or_else(|| {
            CompositedFrameError::RetryLater("all GBM scanout swapchain slots are busy".to_owned())
        })?;

    let fb_handle = ensure_slot_framebuffer(
        &slot,
        &rt.exporter,
        &rt.drm_fd,
        rt.scanout_config.use_opaque,
    )
    .map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("GBM slot framebuffer export failed: {err}"))
    })?;
    let slot_key = u64::from(u32::from(fb_handle));

    let output_u32 = rt.output_size_u32();
    let needs_import = rt
        .scanout_swapchain
        .get_slot(slot_key)
        .is_none_or(|s| s.width() != output_u32.0 || s.height() != output_u32.1);
    let scanout_slot = if needs_import {
        let dmabuf = slot.export().map_err(|err| {
            CompositedFrameError::FallbackToCpu(format!("GBM slot DMA-BUF export failed: {err}"))
        })?;
        match import_dmabuf_into_scanout_swapchain(
            &mut rt.scanout_swapchain,
            rt.panel_host.context(),
            slot_key,
            &dmabuf,
        ) {
            Ok(s) => s,
            Err(GpuError::DeviceLost) => return Err(CompositedFrameError::DeviceLost),
            Err(err) => {
                return Err(CompositedFrameError::FallbackToCpu(format!(
                    "ScanoutSwapchain import failed: {err}"
                )));
            }
        }
    } else {
        rt.scanout_swapchain
            .get_slot(slot_key)
            .expect("scanout slot checked above")
    };

    // Collect committed client explicit-sync timeline points and submit Vulkan acquire waits on
    // the shared queue before sampling client DMA-BUFs in the scene pass.
    let client_syncs = collect_composited_explicit_sync_points(&rt.state);
    if let Err(err) = submit_composited_acquire_waits(
        rt.panel_host.context(),
        &mut rt.explicit_sync,
        &client_syncs,
    ) {
        if matches!(err, GpuError::DeviceLost) {
            signal_all_client_releases(&client_syncs);
            return Err(CompositedFrameError::DeviceLost);
        }
        warn!(
            error = %err,
            "failed to submit composited explicit-sync acquire waits; continuing frame"
        );
    }

    // Check capture work before encoding so steady-state composited frames (the 99.9% case)
    // batch scanout acquire + Stage B scene/blur + scanout release into ONE `queue.submit` call!
    let had_capture_work =
        rt.state.capture.has_work_due() || rt.scene.capture_readback.in_flight_count() > 0;
    let acquire_cmd = encode_scanout_acquire(rt.panel_host.context(), scanout_slot);
    let release_cmd = if !had_capture_work {
        encode_scanout_release(rt.panel_host.context(), scanout_slot)
    } else {
        None
    };

    // `slot_key` is a widened `u32` DRM framebuffer handle (`<= u32::MAX < u64::MAX`), so it
    // never collides with `StageBSceneHost`'s reserved `u64::MAX` intermediate blur source ID.
    let scanout_source_key = Some((slot_key, scanout_slot.generation()));

    // Single-pass Stage B scene composite (dirty Rune panels + Rune SSD + client surfaces +
    // scissor-clipped frosted-glass blur + optional software cursor + optional shader CTM fallback).
    let mut target_spec =
        OutputRenderTargetSpec::unscaled(rt.state.core.focused_output(), output_u32);
    target_spec.color_matrix = rt.shader_ctm.map(|ctm| ctm.to_f32_array());
    let render_res = rt.scene.render_output_frame_into_view_with_cmds(
        &mut rt.state,
        &mut rt.panel_host,
        scanout_slot.view(),
        Some(scanout_slot.texture()),
        scanout_slot.format(),
        target_spec,
        StageBRenderOptions {
            include_cursor: !rt.hw_cursor.is_active(),
            exclude_capture_ui: false,
            only_window: None,
            target_source_key: scanout_source_key,
        },
        acquire_cmd,
        release_cmd,
    );
    if let Err(err) = render_res {
        signal_all_client_releases(&client_syncs);
        return Err(match err {
            GpuError::DeviceLost => CompositedFrameError::DeviceLost,
            other => {
                CompositedFrameError::RetryLater(format!("Stage B scene render failed: {other}"))
            }
        });
    }

    // Run due screenshots / screencopy / async recordings while the rendered scanout texture is
    // still owned by our Vulkan queue so zero-re-render reuse works cleanly, then release for KMS.
    if had_capture_work {
        let rendered_target = scanout_slot
            .supports_copy_src()
            .then(|| (scanout_slot.texture(), scanout_slot.format(), output_u32));
        rt.state.process_wgpu_captures(
            &mut rt.scene,
            &mut rt.panel_host,
            rendered_target,
            !rt.hw_cursor.is_active(),
        );
        if rendered_target.is_some() {
            // Ensure wgpu's layout tracker returns the slot to COLOR_ATTACHMENT_OPTIMAL if a
            // COPY_SRC capture readback transitioned it to TRANSFER_SRC_OPTIMAL.
            restore_color_attachment_layout(rt.panel_host.context(), scanout_slot.view());
        }
        if let Some(post_capture_release) =
            encode_scanout_release(rt.panel_host.context(), scanout_slot)
        {
            let _ = rt
                .panel_host
                .context()
                .queue()
                .submit([post_capture_release]);
        }
    }

    // Bridge compositor release `SYNC_FD` back into each composited client's explicit release
    // timeline point via `PendingReleaseSyncQueue` (non-blocking) before handing off to KMS.
    let release_sync = match attach_composited_release_syncs(
        rt.panel_host.context(),
        &mut rt.explicit_sync,
        &mut rt.pending_release_syncs,
        client_syncs,
    ) {
        Ok(res) => res,
        Err(GpuError::DeviceLost) => return Err(CompositedFrameError::DeviceLost),
        Err(_) => CompositedReleaseSyncResult::NoTargets,
    };

    // Synchronize GPU writes with KMS scanout: reuse the completion `SYNC_FD` already exported for
    // client release syncs when available (saving 2 `vkQueueSubmit`s + `vkGetFenceFdKHR`),
    // otherwise export a fence `SYNC_FD` or fall back cleanly to `wgpu::Device::poll(Wait)`.
    let in_fence = match release_sync {
        CompositedReleaseSyncResult::SyncFd(fd) if rt.supports_in_fence => Some(fd),
        CompositedReleaseSyncResult::AlreadySignaled => None,
        _ if rt.supports_in_fence
            && rt.explicit_sync.is_explicit()
            && rt.explicit_sync.supports_fence_sync_fd_export() =>
        {
            match rt
                .explicit_sync
                .export_fence_sync_fd(rt.panel_host.context())
            {
                Ok(fd) => fd,
                Err(GpuError::DeviceLost) => return Err(CompositedFrameError::DeviceLost),
                Err(err) => {
                    debug!(
                        error = %err,
                        "export_fence_sync_fd failed; falling back to wgpu device poll before KMS flip"
                    );
                    let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: None,
                    });
                    None
                }
            }
        }
        _ => {
            let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
            None
        }
    };

    let cursor_failed = queue_composited_planes(
        &rt.drm_surface,
        output_u32,
        fb_handle,
        in_fence.as_ref().map(AsFd::as_fd),
        &rt.active_overlay_planes,
        &mut rt.hw_cursor,
        rt.first_frame,
    )
    .map_err(|err| {
        CompositedFrameError::RetryLater(format!(
            "DRM commit/page_flip failed for composited GBM frame: {err}"
        ))
    })?;

    rt.active_overlay_planes.clear();
    rt.gbm_swapchain.submitted(&slot);
    rt.pending_frame = Some(PresentedFrame::CompositedGbm { _slot: slot });
    rt.vblank_pending = true;
    rt.first_frame = false;
    rt.needs_redraw = cursor_failed;
    Ok(())
}

fn render_composited_cpu_fallback_frame(rt: &mut DrmRuntime) -> Result<(), GpuError> {
    let (out_w, out_h) = rt.output_size_u32();
    rt.cpu_dumb_ring
        .ensure_allocated(&rt.drm_fd, out_w, out_h)
        .map_err(|err| GpuError::ScanoutTarget(err.to_string()))?;

    let busy_a = rt
        .current_frame
        .as_ref()
        .and_then(PresentedFrame::dumb_slot_index);
    let busy_b = rt
        .pending_frame
        .as_ref()
        .and_then(PresentedFrame::dumb_slot_index);
    let Some((slot_index, dumb_slot)) = rt.cpu_dumb_ring.acquire_free_slot(busy_a, busy_b) else {
        return Err(GpuError::ScanoutTarget(
            "all CPU fallback KMS dumb buffer slots are busy".to_owned(),
        ));
    };

    let format = wgpu::TextureFormat::Bgra8Unorm;
    let _ = rt
        .cpu_fallback
        .ensure_target(rt.panel_host.context(), out_w, out_h, format)?;
    let (target_tex, target_view) = match (
        rt.cpu_fallback.target_texture(),
        rt.cpu_fallback.target_view(),
    ) {
        (Some(tex), Some(view)) => (tex, view),
        _ => {
            return Err(GpuError::ScanoutTarget(
                "CPU fallback render target missing after ensure_target".to_owned(),
            ));
        }
    };

    let client_syncs = collect_composited_explicit_sync_points(&rt.state);
    if let Err(err) = submit_composited_acquire_waits(
        rt.panel_host.context(),
        &mut rt.explicit_sync,
        &client_syncs,
    ) {
        if matches!(err, GpuError::DeviceLost) {
            signal_all_client_releases(&client_syncs);
            return Err(GpuError::DeviceLost);
        }
        warn!(
            error = %err,
            "failed to submit CPU-fallback explicit-sync acquire waits; continuing frame"
        );
    }

    let mut target_spec =
        OutputRenderTargetSpec::unscaled(rt.state.core.focused_output(), (out_w, out_h));
    target_spec.color_matrix = rt.shader_ctm.map(|ctm| ctm.to_f32_array());
    let render_res = rt.scene.render_output_frame_into_view(
        &mut rt.state,
        &mut rt.panel_host,
        target_view,
        Some(target_tex),
        format,
        target_spec,
        StageBRenderOptions {
            include_cursor: !rt.hw_cursor.is_active(),
            exclude_capture_ui: false,
            only_window: None,
            target_source_key: None,
        },
    );
    if let Err(err) = render_res {
        signal_all_client_releases(&client_syncs);
        return Err(err);
    }

    if rt.state.capture.has_work_due() || rt.scene.capture_readback.in_flight_count() > 0 {
        rt.state.process_wgpu_captures(
            &mut rt.scene,
            &mut rt.panel_host,
            Some((target_tex, format, (out_w, out_h))),
            !rt.hw_cursor.is_active(),
        );
    }

    let xrgb_pixels = match rt
        .cpu_fallback
        .readback_for_fourcc(rt.panel_host.context(), DRM_FORMAT_XRGB8888)
    {
        Ok(pixels) => pixels,
        Err(err) => {
            signal_all_client_releases(&client_syncs);
            return Err(err);
        }
    };

    // Readback waited for GPU completion; bridge or signal client release timeline points cleanly.
    let _ = attach_composited_release_syncs(
        rt.panel_host.context(),
        &mut rt.explicit_sync,
        &mut rt.pending_release_syncs,
        client_syncs,
    )?;

    let pitch = dumb_slot.buffer.pitch();
    let fb_handle = dumb_slot.fb;
    {
        let mut mapping = rt
            .drm_fd
            .map_dumb_buffer(&mut dumb_slot.buffer)
            .map_err(|err| GpuError::ScanoutTarget(format!("map_dumb_buffer failed: {err}")))?;
        copy_packed_pixels_to_strided(&xrgb_pixels, out_w, out_h, &mut mapping, pitch)?;
    }

    let cursor_failed = queue_composited_planes(
        &rt.drm_surface,
        (out_w, out_h),
        fb_handle,
        None,
        &rt.active_overlay_planes,
        &mut rt.hw_cursor,
        rt.first_frame,
    )
    .map_err(|err| {
        GpuError::ScanoutTarget(format!(
            "DRM commit/page_flip failed for CPU fallback: {err}"
        ))
    })?;

    rt.active_overlay_planes.clear();
    rt.pending_frame = Some(PresentedFrame::CompositedDumb { slot_index });
    rt.vblank_pending = true;
    rt.first_frame = false;
    rt.needs_redraw = cursor_failed;
    Ok(())
}

/// Full Stage B `GPU_LOST` recovery sequence: tears down all old Vulkan/`wgpu` resources before
/// recreating `VulkanHostContext`, rebuilds `ExplicitSyncPool`, re-advertises Vulkan DMA-BUF
/// formats, resets GBM buffers, and notifies `kylver-shell` to re-upload full `R8` glyph atlases.
fn recover_drm_gpu_lost(rt: &mut DrmRuntime) {
    warn!("GPU_LOST detected on DRM backend; running full Stage B Vulkan recovery");
    rt.pending_release_syncs.signal_all_and_clear();
    rt.explicit_sync.reset_for_gpu_lost();
    rt.scanout_swapchain.clear();
    rt.cpu_fallback.clear();
    rt.client_fb_cache.clear();
    rt.overlay_fb_cache.clear();
    // Preserve `rt.active_overlay_planes` so the next atomic commit disables any overlay planes
    // still active on the CRTC before clearing the tracked list.
    rt.gbm_swapchain.reset_buffers();
    rt.last_frame_direct_scanout = false;

    if let Err(err) = rt.scene.reset_for_gpu_lost(&mut rt.panel_host) {
        warn!(error = %err, "failed to recreate VulkanHostContext / StageBSceneHost after GPU_LOST");
        return;
    }

    rt.explicit_sync = ExplicitSyncPool::new(rt.panel_host.context());
    let _ = rt.state.init_dmabuf_from_vulkan(
        rt.panel_host.context().drm_format_modifiers(),
        Some(&rt.primary_plane_formats),
        Some(rt.render_node.dev_id()),
    );
    let _ = rt.state.update_drm_syncobj_device(rt.drm_fd.clone());
    rt.state.shell.send_gpu_reset();
    rt.state.rune_surfaces.send_gpu_reset();
    rt.needs_redraw = true;
    info!("Stage B DRM GPU_LOST recovery completed");
}

/// Collects and consumes committed [`SurfaceSyncPoints`] across all live client surfaces sampled
/// during a composited DRM frame (windows, subsurfaces, `xdg_popup`s, override-redirect windows,
/// DnD icon, and cursor surface).
fn collect_composited_explicit_sync_points(state: &KylverState) -> Vec<SurfaceSyncPoints> {
    let mut visited: HashSet<ObjectId> = HashSet::new();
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

    let mut sync_points = Vec::new();
    for root in root_surfaces {
        with_surface_tree_downward(
            &root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                if visited.insert(surf.id()) {
                    let points = take_surface_sync_points_from_states(states);
                    if !points.is_empty() {
                        sync_points.push(points);
                    }
                }
            },
            |_, _, ()| true,
        );
    }

    sync_points
}

/// Immediately drains and signals explicit-sync release points committed by windows on inactive
/// workspaces (which are not composited this frame but still receive `wl_surface.frame` callbacks
/// and present Vulkan swapchain images), preventing off-screen Vulkan/GPUI clients from stalling
/// or timing out on `vkAcquireNextImageKHR`.
fn signal_inactive_workspace_explicit_sync_points(state: &KylverState) {
    let active_ws = state.core.active_workspace();
    let mut inactive_roots: Vec<WlSurface> = Vec::new();
    for (&win_id, managed) in &state.windows {
        if state
            .core
            .window(win_id)
            .is_some_and(|w| w.workspace == active_ws)
        {
            continue;
        }
        if let Some(surface) = managed.wl_surface() {
            inactive_roots.push(surface);
        }
        if let ManagedWindow::Wayland(toplevel) = managed {
            for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                inactive_roots.push(popup.wl_surface().clone());
            }
        }
    }
    signal_surface_tree_explicit_sync_points(&inactive_roots);
}

/// Immediately drains and signals all committed explicit-sync release points across all windows
/// while the DRM session is paused on another VT so background Vulkan clients never stall.
fn signal_all_surface_explicit_sync_points(state: &KylverState) {
    let mut roots: Vec<WlSurface> = Vec::new();
    for managed in state.windows.values() {
        if let Some(surface) = managed.wl_surface() {
            roots.push(surface);
        }
        if let ManagedWindow::Wayland(toplevel) = managed {
            for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                roots.push(popup.wl_surface().clone());
            }
        }
    }
    signal_surface_tree_explicit_sync_points(&roots);
}

fn signal_surface_tree_explicit_sync_points(roots: &[WlSurface]) {
    if roots.is_empty() {
        return;
    }
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut pending: Vec<SurfaceSyncPoints> = Vec::new();
    for root in roots {
        with_surface_tree_downward(
            root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                if visited.insert(surf.id()) {
                    let pts = take_surface_sync_points_from_states(states);
                    if pts.release_point.is_some() {
                        pending.push(pts);
                    }
                }
            },
            |_, _, ()| true,
        );
    }
    signal_all_client_releases(&pending);
}

/// Imports every client acquire timeline point's `SYNC_FD` into `explicit_sync` and submits a
/// batched wait on `ctx`'s Vulkan queue before compositing samples those buffers.
fn submit_composited_acquire_waits(
    ctx: &VulkanHostContext,
    explicit_sync: &mut ExplicitSyncPool,
    client_syncs: &[SurfaceSyncPoints],
) -> Result<(), GpuError> {
    if client_syncs.is_empty() || !explicit_sync.is_explicit() {
        return Ok(());
    }

    let mut waits: Vec<AcquireSyncHandle> = Vec::new();
    for points in client_syncs {
        if points.acquire_point.is_none() {
            continue;
        }
        match points.export_acquire_sync_file() {
            Ok(Some(acquire_fd)) => match explicit_sync.import_acquire_sync_fd(acquire_fd) {
                Ok(handle) => {
                    if !handle.is_noop() {
                        waits.push(handle);
                    }
                }
                Err(err) => {
                    for handle in waits {
                        explicit_sync.cancel_acquire(handle);
                    }
                    return Err(err);
                }
            },
            Ok(None) => {}
            Err(err) => {
                debug!(
                    error = %err,
                    "failed to export client acquire sync_file for composited DRM frame"
                );
            }
        }
    }

    if waits.is_empty() {
        return Ok(());
    }

    if let Err(err) = explicit_sync.submit_wait_and_signal_batch(ctx, &waits, None) {
        for handle in waits {
            explicit_sync.cancel_acquire(handle);
        }
        return Err(err);
    }

    Ok(())
}

/// Outcome of [`attach_composited_release_syncs`], allowing the caller to reuse the exported
/// GPU-completion `SYNC_FD` directly as KMS `IN_FENCE_FD` without a second Vulkan fence export.
enum CompositedReleaseSyncResult {
    /// No composited client had an explicit-sync release point (or explicit sync fell back).
    NoTargets,
    /// GPU work was already complete when release sync ran (`fd == -1` or waited via `poll(Wait)`).
    AlreadySignaled,
    /// Live `sync_file` FD signaling completion of the composited frame on the Vulkan queue.
    SyncFd(OwnedFd),
}

/// Signals a compositor release semaphore after compositing and attaches the resulting `SYNC_FD` to
/// every client surface's release timeline point via `PendingReleaseSyncQueue` (never blocking).
fn attach_composited_release_syncs(
    ctx: &VulkanHostContext,
    explicit_sync: &mut ExplicitSyncPool,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    client_syncs: Vec<SurfaceSyncPoints>,
) -> Result<CompositedReleaseSyncResult, GpuError> {
    let release_targets: Vec<SurfaceSyncPoints> = client_syncs
        .into_iter()
        .filter(|pts| pts.release_point.is_some())
        .collect();
    if release_targets.is_empty() {
        return Ok(CompositedReleaseSyncResult::NoTargets);
    }

    if !explicit_sync.is_explicit() {
        let _ = ctx.device().poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        signal_all_client_releases(&release_targets);
        return Ok(CompositedReleaseSyncResult::AlreadySignaled);
    }

    let release_handle = match explicit_sync.prepare_release_sync() {
        Ok(handle) => handle,
        Err(err) => {
            if matches!(err, GpuError::DeviceLost) {
                signal_all_client_releases(&release_targets);
                return Err(GpuError::DeviceLost);
            }
            warn!(
                error = %err,
                "prepare_release_sync failed; falling back to device poll before signaling client releases"
            );
            let _ = ctx.device().poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
            signal_all_client_releases(&release_targets);
            return Ok(CompositedReleaseSyncResult::AlreadySignaled);
        }
    };

    let exported_fd = match explicit_sync.submit_wait_and_signal_batch(
        ctx,
        &[],
        Some(&release_handle),
    ) {
        Ok(fd) => fd,
        Err(err) => {
            explicit_sync.cancel_release(release_handle);
            if matches!(err, GpuError::DeviceLost) {
                signal_all_client_releases(&release_targets);
                return Err(GpuError::DeviceLost);
            }
            warn!(
                error = %err,
                "submit_wait_and_signal_batch (release) failed; falling back to device poll before signaling client releases"
            );
            let _ = ctx.device().poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
            signal_all_client_releases(&release_targets);
            return Ok(CompositedReleaseSyncResult::AlreadySignaled);
        }
    };

    let Some(master_fd) = exported_fd else {
        // Already signaled (`fd == -1`); signal all client release points immediately.
        signal_all_client_releases(&release_targets);
        return Ok(CompositedReleaseSyncResult::AlreadySignaled);
    };

    for points in release_targets {
        let dup_fd = match fcntl_dupfd_cloexec(&master_fd, 0) {
            Ok(fd) => fd,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to dup release SYNC_FD; signaling client release point directly"
                );
                let _ = points.signal_release();
                continue;
            }
        };
        match points.import_release_sync_file(dup_fd) {
            Ok(ReleaseSyncOutcome::Pending(pending)) => pending_release_syncs.push(pending),
            Ok(ReleaseSyncOutcome::SignaledImmediately | ReleaseSyncOutcome::NoReleasePoint) => {}
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to attach release SYNC_FD to client timeline point; signaling directly"
                );
                let _ = points.signal_release();
            }
        }
    }

    Ok(CompositedReleaseSyncResult::SyncFd(master_fd))
}

fn signal_all_client_releases(client_syncs: &[SurfaceSyncPoints]) {
    for points in client_syncs {
        if let Err(err) = points.signal_release() {
            warn!(
                error = %err,
                "failed to signal client explicit-sync release point"
            );
        }
    }
}

/// Returns `true` if an interactive above-window shell panel (`Overlay` / `Top` / `Bar`), X11
/// override-redirect window, or native `xdg_popup` lies beneath the current logical pointer
/// position (in which case pointer clicks must target that overlay rather than window SSD chrome).
fn pointer_obstructed_above_windows(state: &KylverState) -> bool {
    if state.core.is_overview_active() {
        return true;
    }
    let px = state.pointer_location.x;
    let py = state.pointer_location.y;
    let has_fullscreen = state.core.has_active_fullscreen();

    // 1. Above-window visible shell panels (excluding click-through HUDs).
    for panel in state.shell.visible_panels_front_to_back() {
        if panel.role == PanelRole::Hud {
            continue;
        }
        if matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom) {
            continue;
        }
        if has_fullscreen && panel.layer != PanelLayer::Overlay {
            continue;
        }
        if panel.geometry.contains(px, py) {
            return true;
        }
    }

    // 2. X11 override-redirect windows (menus, tooltips, dropdowns).
    for or_win in state.override_redirect_windows.iter().rev() {
        if !or_win.alive() || or_win.wl_surface().is_none() {
            continue;
        }
        let geo = or_win.geometry();
        if px >= f64::from(geo.loc.x)
            && py >= f64::from(geo.loc.y)
            && px < f64::from(geo.loc.x + geo.size.w.max(1))
            && py < f64::from(geo.loc.y + geo.size.h.max(1))
        {
            return true;
        }
    }

    // 3. Native Wayland `xdg_popup` trees.
    let mut ordered: Vec<(WindowId, WindowPose)> = state
        .core
        .windows_back_to_front()
        .into_iter()
        .map(|w| {
            (
                w.id,
                state
                    .visual_pose(w.id)
                    .unwrap_or_else(|| w.desired_pose.clone()),
            )
        })
        .collect();
    ordered.sort_by_key(|(id, pose)| (pose.z_index, *id));
    ordered.reverse();

    for (win_id, pose) in ordered {
        let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
            continue;
        };
        let insets = crate::ssd_input::window_content_insets(
            state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose.rect);
        let win_origin_x = content_rect.x.round() as i32;
        let win_origin_y = content_rect.y.round() as i32;
        for (popup, popup_loc) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
            let popup_geo_loc = popup.geometry().loc;
            let popup_origin_x = f64::from(win_origin_x + popup_loc.x - popup_geo_loc.x);
            let popup_origin_y = f64::from(win_origin_y + popup_loc.y - popup_geo_loc.y);
            let rel: Point<f64, Logical> = (px - popup_origin_x, py - popup_origin_y).into();
            if under_from_surface_tree(popup.wl_surface(), rel, (0, 0), WindowSurfaceType::ALL)
                .is_some()
            {
                return true;
            }
        }
    }

    false
}

fn ensure_slot_framebuffer(
    slot: &Slot<GbmBuffer>,
    exporter: &GbmFramebufferExporter<DrmDeviceFd>,
    drm_fd: &DrmDeviceFd,
    use_opaque: bool,
) -> anyhow::Result<framebuffer::Handle> {
    if let Some(fb) = slot.userdata().get::<GbmFramebuffer>() {
        return Ok(*fb.as_ref());
    }
    let fb = exporter
        .add_framebuffer(drm_fd, ExportBuffer::Allocator(slot), use_opaque)
        .map_err(|err| anyhow::anyhow!("GbmFramebufferExporter::add_framebuffer failed: {err}"))?
        .context("GbmFramebufferExporter returned None for allocated GBM buffer")?;
    let handle = *fb.as_ref();
    slot.userdata().insert_if_missing(|| fb);
    Ok(handle)
}

fn import_dmabuf_into_scanout_swapchain<'a>(
    swapchain: &'a mut ScanoutSwapchain,
    ctx: &VulkanHostContext,
    slot_key: u64,
    dmabuf: &Dmabuf,
) -> Result<&'a kylver_gpu::ScanoutSlot, GpuError> {
    let size = dmabuf.size();
    let width = u32::try_from(size.w.max(0)).unwrap_or(0);
    let height = u32::try_from(size.h.max(0)).unwrap_or(0);
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);

    let mut planes: Vec<DmabufPlaneDesc<'_>> = Vec::with_capacity(MAX_DMABUF_PLANES);
    for ((fd, offset), stride) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .take(MAX_DMABUF_PLANES)
    {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }

    let desc = ScanoutDmabufDesc {
        width,
        height,
        fourcc,
        modifier,
        planes: &planes,
    };
    swapchain.import_slot(ctx, slot_key, &desc)
}

fn restore_color_attachment_layout(ctx: &VulkanHostContext, view: &wgpu::TextureView) {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-scanout-restore-color-layout"),
        });
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-scanout-restore-color-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    let _ = ctx.queue().submit([encoder.finish()]);
}

#[expect(
    clippy::too_many_arguments,
    reason = "atomic KMS multi-plane commit needs primary FB/fence, overlay plane configs, previously active overlay planes to disable, cursor plane state, and modeset flag"
)]
fn queue_direct_scanout_planes(
    drm_surface: &DrmSurface,
    output_size: (u32, u32),
    primary_fb: framebuffer::Handle,
    primary_fence: Option<BorrowedFd<'_>>,
    overlay_plane_configs: Vec<(plane::Handle, PlaneConfig<'static>)>,
    previously_active_overlays: &[plane::Handle],
    assigned_overlay_handles: &[plane::Handle],
    cursor_plane_state: Option<PlaneState<'static>>,
    first_frame: bool,
) -> Result<(), smithay::backend::drm::DrmError> {
    let size_i32 = (
        i32::try_from(output_size.0).unwrap_or(1),
        i32::try_from(output_size.1).unwrap_or(1),
    );
    let mut planes: Vec<PlaneState<'_>> =
        Vec::with_capacity(1 + overlay_plane_configs.len() + previously_active_overlays.len() + 1);
    planes.push(PlaneState {
        handle: drm_surface.plane(),
        config: Some(PlaneConfig {
            src: Rectangle::from_size(size_i32.into()).to_f64(),
            dst: Rectangle::from_size(size_i32.into()),
            transform: Transform::Normal,
            alpha: 1.0,
            damage_clips: None,
            fb: primary_fb,
            fence: primary_fence,
        }),
    });

    if !drm_surface.is_legacy() {
        for (handle, config) in overlay_plane_configs {
            planes.push(PlaneState {
                handle,
                config: Some(config),
            });
        }
        for &prev_handle in previously_active_overlays {
            if !assigned_overlay_handles.contains(&prev_handle) {
                planes.push(PlaneState {
                    handle: prev_handle,
                    config: None,
                });
            }
        }
        if let Some(cursor_state) = cursor_plane_state {
            planes.push(cursor_state);
        }
    }

    if first_frame || drm_surface.commit_pending() {
        drm_surface.commit(planes, true)
    } else {
        drm_surface.page_flip(planes, true)
    }
}

/// Queues a composited primary plane framebuffer together with atomic disables for any previously
/// active overlay planes and the current hardware cursor plane state.
///
/// Returns `Ok(true)` if the atomic cursor plane rejected the commit and was disabled (caller
/// should schedule a redraw so the software cursor appears immediately on the next frame).
fn queue_composited_planes(
    drm_surface: &DrmSurface,
    output_size: (u32, u32),
    primary_fb: framebuffer::Handle,
    primary_fence: Option<BorrowedFd<'_>>,
    previously_active_overlays: &[plane::Handle],
    hw_cursor: &mut DrmHardwareCursor,
    first_frame: bool,
) -> Result<bool, smithay::backend::drm::DrmError> {
    let cursor_active = hw_cursor.is_active();
    let res = queue_direct_scanout_planes(
        drm_surface,
        output_size,
        primary_fb,
        primary_fence,
        Vec::new(),
        previously_active_overlays,
        &[],
        hw_cursor.atomic_plane_state(),
        first_frame,
    );
    match res {
        Ok(()) => {
            hw_cursor.mark_atomic_commit_applied();
            Ok(false)
        }
        Err(err) if cursor_active && !drm_surface.is_legacy() => {
            warn!(
                error = %err,
                "DRM atomic commit with hardware cursor plane failed; falling back to software cursor"
            );
            hw_cursor.disable_after_error();
            let disable_cursor = hw_cursor.atomic_plane_state();
            queue_direct_scanout_planes(
                drm_surface,
                output_size,
                primary_fb,
                primary_fence,
                Vec::new(),
                previously_active_overlays,
                &[],
                disable_cursor,
                first_frame,
            )?;
            hw_cursor.mark_atomic_commit_applied();
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

/// Packs straight RGBA8 cursor pixels (`src_w × src_h`) into a `dst_w × dst_h` little-endian
/// premultiplied `DRM_FORMAT_ARGB8888` (`[B, G, R, A]`) buffer with row stride `dst_pitch` bytes.
///
/// Pixels outside the bounded sprite area `(0..src_w, 0..src_h)` are guaranteed transparent
/// (`[0, 0, 0, 0]`).
/// Packs an already premultiplied little-endian `ARGB8888` (`[B, G, R, A]`) cursor sprite into a
/// zero-cleared KMS cursor dumb buffer.
fn pack_argb8888_premul_cursor(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    dst_pitch: u32,
) -> Result<(), String> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("cursor dimensions must be non-zero".to_owned());
    }
    if src_w > dst_w || src_h > dst_h {
        return Err(format!(
            "cursor sprite ({src_w}x{src_h}) exceeds cursor buffer ({dst_w}x{dst_h})"
        ));
    }
    let min_pitch = dst_w
        .checked_mul(4)
        .ok_or_else(|| "cursor row pitch overflow".to_owned())?;
    if dst_pitch < min_pitch {
        return Err(format!(
            "cursor dumb buffer pitch ({dst_pitch}) is smaller than minimum ({min_pitch})"
        ));
    }
    let src_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "cursor source size overflow".to_owned())?;
    if src_bgra.len() < src_len {
        return Err(format!(
            "cursor source ARGB8888 buffer too short: {} < {src_len}",
            src_bgra.len()
        ));
    }
    let dst_len = (dst_pitch as usize)
        .checked_mul(dst_h as usize)
        .ok_or_else(|| "cursor destination size overflow".to_owned())?;
    if dst.len() < dst_len {
        return Err(format!(
            "cursor destination buffer too short: {} < {dst_len}",
            dst.len()
        ));
    }

    dst[..dst_len].fill(0);

    let src_stride = (src_w as usize) * 4;
    let dst_stride = dst_pitch as usize;
    for y in 0..(src_h as usize) {
        let src_row = &src_bgra[y * src_stride..(y + 1) * src_stride];
        let dst_row = &mut dst[y * dst_stride..y * dst_stride + src_stride];
        dst_row.copy_from_slice(src_row);
    }
    Ok(())
}

/// Packs straight-alpha `RGBA8` pixels into a zero-cleared premultiplied `ARGB8888` cursor buffer
/// (retained for unit tests).
#[cfg(test)]
fn pack_rgba_to_argb8888_cursor(
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    dst_pitch: u32,
) -> Result<(), String> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("cursor dimensions must be non-zero".to_owned());
    }
    if src_w > dst_w || src_h > dst_h {
        return Err(format!(
            "cursor sprite ({src_w}x{src_h}) exceeds cursor buffer ({dst_w}x{dst_h})"
        ));
    }
    let min_pitch = dst_w
        .checked_mul(4)
        .ok_or_else(|| "cursor row pitch overflow".to_owned())?;
    if dst_pitch < min_pitch {
        return Err(format!(
            "cursor dumb buffer pitch ({dst_pitch}) is smaller than minimum ({min_pitch})"
        ));
    }
    let src_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "cursor source size overflow".to_owned())?;
    if src_rgba.len() < src_len {
        return Err(format!(
            "cursor source RGBA buffer too short: {} < {src_len}",
            src_rgba.len()
        ));
    }
    let dst_len = (dst_pitch as usize)
        .checked_mul(dst_h as usize)
        .ok_or_else(|| "cursor destination size overflow".to_owned())?;
    if dst.len() < dst_len {
        return Err(format!(
            "cursor destination buffer too short: {} < {dst_len}",
            dst.len()
        ));
    }

    dst[..dst_len].fill(0);

    let src_stride = (src_w as usize) * 4;
    let dst_stride = dst_pitch as usize;
    for y in 0..(src_h as usize) {
        let src_row = &src_rgba[y * src_stride..(y + 1) * src_stride];
        let dst_row = &mut dst[y * dst_stride..y * dst_stride + src_stride];
        for x in 0..(src_w as usize) {
            let offset = x * 4;
            let r = src_row[offset];
            let g = src_row[offset + 1];
            let b = src_row[offset + 2];
            let a = src_row[offset + 3];
            let pr = ((u16::from(r) * u16::from(a) + 127) / 255) as u8;
            let pg = ((u16::from(g) * u16::from(a) + 127) / 255) as u8;
            let pb = ((u16::from(b) * u16::from(a) + 127) / 255) as u8;
            dst_row[offset] = pb;
            dst_row[offset + 1] = pg;
            dst_row[offset + 2] = pr;
            dst_row[offset + 3] = a;
        }
    }
    Ok(())
}

fn classify_cursor_status(
    status: &CursorImageStatus,
    force_default_cursor: bool,
    pointer_locked: bool,
    named_spec: Option<(u32, u32, i32, i32)>,
    surface_info: Option<(u32, u32, i32, i32, bool, bool)>,
) -> HardwareCursorSource {
    let default_dims = (
        u32::try_from(CURSOR_WIDTH.max(1)).unwrap_or(16),
        u32::try_from(CURSOR_HEIGHT.max(1)).unwrap_or(22),
        0,
        0,
    );
    if force_default_cursor {
        let (width, height, hotspot_x, hotspot_y) = named_spec.unwrap_or(default_dims);
        return HardwareCursorSource::DefaultOrNamed {
            width,
            height,
            hotspot_x,
            hotspot_y,
        };
    }
    if pointer_locked {
        return HardwareCursorSource::Hidden;
    }
    match status {
        CursorImageStatus::Hidden => HardwareCursorSource::Hidden,
        CursorImageStatus::Named(_) => {
            let (width, height, hotspot_x, hotspot_y) = named_spec.unwrap_or(default_dims);
            HardwareCursorSource::DefaultOrNamed {
                width,
                height,
                hotspot_x,
                hotspot_y,
            }
        }
        CursorImageStatus::Surface(_) => match surface_info {
            Some((width, height, hotspot_x, hotspot_y, is_argb8888, can_upload_to_dumb)) => {
                HardwareCursorSource::Surface {
                    width,
                    height,
                    hotspot_x,
                    hotspot_y,
                    is_argb8888,
                    can_upload_to_dumb,
                }
            }
            None => HardwareCursorSource::Surface {
                width: 0,
                height: 0,
                hotspot_x: 0,
                hotspot_y: 0,
                is_argb8888: false,
                can_upload_to_dumb: false,
            },
        },
    }
}

fn plan_hardware_cursor(
    caps: &HardwareCursorCaps,
    available: bool,
    source: HardwareCursorSource,
    pointer_pos: (i32, i32),
) -> HardwareCursorPlan {
    match source {
        HardwareCursorSource::Hidden => HardwareCursorPlan::HideHardware,
        HardwareCursorSource::DefaultOrNamed {
            width,
            height,
            hotspot_x,
            hotspot_y,
        } => {
            if !available {
                return HardwareCursorPlan::FallbackSoftware;
            }
            let candidate = HardwareCursorCandidate {
                width,
                height,
                hotspot_x,
                hotspot_y,
                x: pointer_pos.0,
                y: pointer_pos.1,
                visible: true,
                is_argb8888: true,
            };
            if evaluate_hardware_cursor(caps, &candidate) {
                HardwareCursorPlan::UseHardware {
                    x: pointer_pos.0,
                    y: pointer_pos.1,
                    hotspot_x,
                    hotspot_y,
                }
            } else {
                HardwareCursorPlan::FallbackSoftware
            }
        }
        HardwareCursorSource::Surface {
            width,
            height,
            hotspot_x,
            hotspot_y,
            is_argb8888,
            can_upload_to_dumb,
        } => {
            if !available || !can_upload_to_dumb {
                return HardwareCursorPlan::FallbackSoftware;
            }
            let candidate = HardwareCursorCandidate {
                width,
                height,
                hotspot_x,
                hotspot_y,
                x: pointer_pos.0,
                y: pointer_pos.1,
                visible: true,
                is_argb8888,
            };
            if evaluate_hardware_cursor(caps, &candidate) {
                HardwareCursorPlan::UseHardware {
                    x: pointer_pos.0,
                    y: pointer_pos.1,
                    hotspot_x,
                    hotspot_y,
                }
            } else {
                HardwareCursorPlan::FallbackSoftware
            }
        }
    }
}

fn inspect_cursor_surface_spec(surface: &WlSurface) -> Option<(u32, u32, i32, i32, bool, bool)> {
    if !surface.alive() {
        return None;
    }
    let hotspot = with_states(surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
            .unwrap_or_default()
    });
    let size =
        with_renderer_surface_state(surface, |rs| rs.surface_size().or_else(|| rs.buffer_size()))
            .flatten()?;
    let width = u32::try_from(size.w.max(0)).unwrap_or(0);
    let height = u32::try_from(size.h.max(0)).unwrap_or(0);
    // Custom Wayland client cursor surfaces (which may use DMA-BUF, subsurfaces, or client SHM
    // mappings) transparently fall back to software compositing in `StageBSceneHost` so `drm.rs`
    // stays 100% safe Rust without raw SHM pointer reads.
    Some((width, height, hotspot.x, hotspot.y, true, false))
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_set_cursor2(
    drm_fd: &DrmDeviceFd,
    crtc: crtc::Handle,
    buffer: &DumbBuffer,
    hotspot: (i32, i32),
) -> std::io::Result<()> {
    ControlDevice::set_cursor2(drm_fd, crtc, Some(buffer), hotspot)
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_move_cursor(
    drm_fd: &DrmDeviceFd,
    crtc: crtc::Handle,
    pos: (i32, i32),
) -> std::io::Result<()> {
    ControlDevice::move_cursor(drm_fd, crtc, pos)
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_clear_cursor(drm_fd: &DrmDeviceFd, crtc: crtc::Handle) -> std::io::Result<()> {
    ControlDevice::set_cursor2(drm_fd, crtc, Option::<&DumbBuffer>::None, (0, 0))
}

/// Cheap O(N) pre-check before running full Direct Scanout evaluation: returns `true` only when
/// at least one active-workspace window covers the entire output and no global compositor mode
/// (overview, workspace slide, active grab) precludes direct scanout.
fn has_potential_direct_scanout_candidate(state: &KylverState, output_size: Size) -> bool {
    if state.core.is_overview_active()
        || state.reconciler.is_workspace_sliding()
        || state.core.active_grab().is_some()
    {
        return false;
    }
    if state.core.has_active_fullscreen() {
        return true;
    }
    let out_w = output_size.width as f32;
    let out_h = output_size.height as f32;
    state.core.windows_back_to_front().into_iter().any(|win| {
        let pose = state
            .visual_pose(win.id)
            .unwrap_or_else(|| win.desired_pose.clone());
        pose.rect.x.abs() <= 1.0
            && pose.rect.y.abs() <= 1.0
            && (pose.rect.width - out_w).abs() <= 1.0
            && (pose.rect.height - out_h).abs() <= 1.0
    })
}

/// Evaluates zero-copy primary + multi-plane KMS overlay scanout for the current DRM output state.
fn evaluate_drm_multi_plane_scanout(
    state: &KylverState,
    scene: &StageBSceneHost,
    panel_host: &MemfdPanelHost,
    caps: &OutputScanoutCaps,
    overlay_planes: &[OverlayPlaneCaps],
) -> MultiPlaneScanoutDecision {
    let mut candidates = Vec::new();
    let mut blockers = Vec::new();
    let mut promotable_overlays = Vec::new();

    let has_fullscreen = state.core.has_active_fullscreen();
    let phys_scale = caps.scale.max(0.05);

    if state.capture.has_work_due() || state.capture.is_recording() {
        blockers.push(OverlayBlocker {
            kind: OverlayBlockerKind::CaptureInProgress,
            rect: caps.output_rect(),
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        });
    }

    if state.core.active_grab().is_some()
        || scene.has_active_crossfades()
        || state.core.is_overview_active()
        || state.reconciler.is_workspace_sliding()
    {
        blockers.push(OverlayBlocker {
            kind: OverlayBlockerKind::ActiveDragOrCrossfade,
            rect: Rect::default(),
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        });
    }

    for panel in state.shell.visible_panels_front_to_back() {
        let hidden_by_fullscreen =
            has_fullscreen && matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top);
        let behind_windows = matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom);
        if hidden_by_fullscreen || behind_windows {
            continue;
        }
        let kind = classify_shell_panel_blocker(panel);
        let phys_rect = scale_rect(panel_geometry_rect(panel), phys_scale);
        blockers.push(OverlayBlocker {
            kind,
            rect: phys_rect,
            visible: panel.visible,
            blur_px: panel.last_glass.blur_px,
            opacity_u8: panel.last_glass.opacity_u8,
        });

        if panel.visible
            && matches!(
                kind,
                OverlayBlockerKind::HudOrOsd | OverlayBlockerKind::NotificationToast
            )
        {
            let exported = panel_host
                .panel(panel.id)
                .and_then(MemfdPanelSurface::exported_dmabuf);
            let (has_dmabuf, format) = match exported {
                Some(dmabuf) => (
                    true,
                    ScanoutFormatModifier::new(dmabuf.fourcc, dmabuf.modifier),
                ),
                None => (false, ScanoutFormatModifier::new(0, DRM_FORMAT_MOD_INVALID)),
            };
            promotable_overlays.push(OverlayPromotionCandidate {
                panel_id: panel.id.0,
                kind,
                rect: phys_rect,
                blur_px: panel.last_glass.blur_px,
                opacity_u8: panel.last_glass.opacity_u8,
                format,
                has_dmabuf,
            });
        }
    }

    for or_win in &state.override_redirect_windows {
        if !or_win.alive() {
            continue;
        }
        let geo = or_win.geometry();
        if geo.size.w > 0 && geo.size.h > 0 {
            blockers.push(OverlayBlocker {
                kind: OverlayBlockerKind::ShellPanel,
                rect: scale_rect(
                    Rect::new(
                        geo.loc.x as f32,
                        geo.loc.y as f32,
                        geo.size.w as f32,
                        geo.size.h as f32,
                    ),
                    phys_scale,
                ),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }
    }

    let force_default_cursor = state.shell.has_visible_overlay_or_launcher();
    let cursor_hidden = !force_default_cursor
        && (state.is_pointer_locked() || matches!(state.cursor_status, CursorImageStatus::Hidden));
    if !cursor_hidden {
        blockers.push(OverlayBlocker {
            kind: OverlayBlockerKind::SoftwareCursor,
            rect: scale_rect(
                Rect::new(
                    state.pointer_location.x as f32,
                    state.pointer_location.y as f32,
                    CURSOR_WIDTH as f32,
                    CURSOR_HEIGHT as f32,
                ),
                phys_scale,
            ),
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        });
    }

    let mut ordered: Vec<(WindowId, WindowPose)> = state
        .core
        .windows_back_to_front()
        .into_iter()
        .map(|win| {
            let pose = state
                .visual_pose(win.id)
                .unwrap_or_else(|| win.desired_pose.clone());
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
        let Some(buffer_id) = state.lookup_client_buffer_id(&info.wl_buffer) else {
            continue;
        };
        let ssd_spec =
            build_ssd_window_spec_with_policy(state, win_id, None, scene.ssd_negotiation());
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
        let has_animation = scene.has_active_crossfades()
            || state.core.grabbed_window() == Some(win_id)
            || state.core.window(win_id).is_some_and(|w| {
                let dp = &w.desired_pose;
                (dp.rect.x - pose.rect.x).abs() > 0.5
                    || (dp.rect.y - pose.rect.y).abs() > 0.5
                    || (dp.rect.width - pose.rect.width).abs() > 0.5
                    || (dp.rect.height - pose.rect.height).abs() > 0.5
            });
        let requires_explicit_sync = surface_sync_points(&wl_surface).acquire_point.is_some();

        candidates.push(ScanoutCandidateSurface {
            window_id: win_id,
            buffer_id: buffer_id.0,
            rect: scale_rect(pose.rect, phys_scale),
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
            requires_explicit_sync,
        });
    }

    evaluate_multi_plane_scanout(
        caps,
        overlay_planes,
        &candidates,
        &blockers,
        &promotable_overlays,
    )
}

fn classify_shell_panel_blocker(panel: &ShellPanelRecord) -> OverlayBlockerKind {
    match panel.panel_key.as_str() {
        CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY => OverlayBlockerKind::CaptureOverlay,
        _ => match panel.role {
            PanelRole::Notification => OverlayBlockerKind::NotificationToast,
            PanelRole::Hud => OverlayBlockerKind::HudOrOsd,
            PanelRole::Modal => OverlayBlockerKind::BackdropScrim,
            _ => OverlayBlockerKind::ShellPanel,
        },
    }
}

fn panel_geometry_rect(panel: &ShellPanelRecord) -> Rect {
    Rect::new(
        panel.geometry.x as f32,
        panel.geometry.y as f32,
        panel.geometry.width as f32,
        panel.geometry.height as f32,
    )
}

fn scale_rect(rect: Rect, scale: f32) -> Rect {
    Rect::new(
        rect.x * scale,
        rect.y * scale,
        rect.width * scale,
        rect.height * scale,
    )
}

fn rect_to_physical_i32(rect: Rect) -> Option<Rectangle<i32, smithay::utils::Physical>> {
    if !(rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite())
    {
        return None;
    }
    let w = rect.width.round() as i32;
    let h = rect.height.round() as i32;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(Rectangle::new(
        (rect.x.round() as i32, rect.y.round() as i32).into(),
        (w, h).into(),
    ))
}

struct SurfaceScanoutInfo {
    wl_buffer: WlBuffer,
    fourcc: u32,
    modifier: u64,
    buffer_transform: OutputTransform,
    is_opaque: bool,
}

fn inspect_surface_scanout_info(surface: &WlSurface) -> Option<SurfaceScanoutInfo> {
    let (wl_buffer, buffer_transform, is_opaque) = if let Some(Some(info)) =
        with_renderer_surface_state(surface, |rs| {
            let buffer = rs.buffer()?;
            let wl_buffer: WlBuffer = (**buffer).clone();
            let dst = rs.surface_size().or_else(|| rs.buffer_size())?;
            let is_opaque = rs.opaque_regions().is_some_and(|regions| {
                regions
                    .iter()
                    .any(|r| r.loc.x <= 0 && r.loc.y <= 0 && r.size.w >= dst.w && r.size.h >= dst.h)
            });
            Some((
                wl_buffer,
                map_smithay_transform(rs.buffer_transform()),
                is_opaque,
            ))
        }) {
        info
    } else {
        with_states(surface, |states| {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            let attrs = guard.current();
            let BufferAssignment::NewBuffer(ref wl_buffer) = *attrs.buffer.as_ref()? else {
                return None;
            };
            Some((
                wl_buffer.clone(),
                map_smithay_transform(attrs.buffer_transform.into()),
                false,
            ))
        })?
    };

    let dmabuf = get_dmabuf(&wl_buffer).ok()?;
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);
    let format_opaque = fourcc_to_client_format(fourcc).is_some_and(|f| f.is_opaque);
    Some(SurfaceScanoutInfo {
        wl_buffer,
        fourcc,
        modifier,
        buffer_transform,
        is_opaque: is_opaque || format_opaque,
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

fn ensure_panel_overlay_framebuffer(
    drm_fd: &DrmDeviceFd,
    gbm: &GbmDevice<DrmDeviceFd>,
    render_node: DrmNode,
    panel_host: &MemfdPanelHost,
    cache: &mut HashMap<PanelId, CachedOverlayFb>,
    panel_id: PanelId,
) -> Option<(Arc<GbmFramebuffer>, u32, u32)> {
    let panel = panel_host.panel(panel_id)?;
    let generation = panel.target_generation();
    if let Some(cached) = cache.get(&panel_id)
        && cached.target_generation == generation
    {
        return Some((Arc::clone(&cached.fb), cached.width, cached.height));
    }

    let exported = panel.exported_dmabuf()?;
    let dmabuf = smithay_dmabuf_from_exported(exported, render_node)?;
    let gbm_fb = framebuffer_from_dmabuf(drm_fd, gbm, &dmabuf, false, true).ok()?;
    let fb_arc = Arc::new(gbm_fb);
    cache.insert(
        panel_id,
        CachedOverlayFb {
            target_generation: generation,
            fb: Arc::clone(&fb_arc),
            width: exported.width,
            height: exported.height,
        },
    );
    Some((fb_arc, exported.width, exported.height))
}

fn smithay_dmabuf_from_exported(exported: &ExportedDmabuf, node: DrmNode) -> Option<Dmabuf> {
    let fourcc = Fourcc::try_from(exported.fourcc).ok()?;
    let modifier = Modifier::from(exported.modifier);
    let w = i32::try_from(exported.width).ok()?;
    let h = i32::try_from(exported.height).ok()?;
    if w <= 0 || h <= 0 {
        return None;
    }
    let dup_fd = fcntl_dupfd_cloexec(&exported.fd, 0).ok()?;
    let mut builder = Dmabuf::builder((w, h), fourcc, modifier, DmabufFlags::empty());
    builder.set_node(node);
    if !builder.add_plane(dup_fd, 0, exported.offset, exported.stride) {
        return None;
    }
    builder.build()
}

fn extract_committed_wayland_buffer(
    surface: &WlSurface,
) -> Option<(WlBuffer, Option<RendererBuffer>)> {
    if let Some(Some(pair)) = with_renderer_surface_state(surface, |rs| {
        let held = rs.buffer()?.clone();
        let wl_buf: WlBuffer = (*held).clone();
        Some((wl_buf, Some(held)))
    }) {
        return Some(pair);
    }

    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        let BufferAssignment::NewBuffer(ref wl_buf) = *attrs.buffer.as_ref()? else {
            return None;
        };
        Some((wl_buf.clone(), None))
    })
}

fn collect_primary_plane_formats(plane_info: &PlaneInfo) -> Vec<ScanoutFormatModifier> {
    plane_info
        .formats
        .iter()
        .map(|fmt| ScanoutFormatModifier::new(fmt.code as u32, u64::from(fmt.modifier)))
        .collect()
}

/// Returns `true` if `fourcc` carries an alpha channel suitable for KMS overlay blending.
const fn fourcc_has_alpha(fourcc: u32) -> bool {
    matches!(
        fourcc,
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_ARGB2101010 | DRM_FORMAT_ABGR2101010
    )
}

/// Builds an [`OverlayPlaneCaps`] descriptor from a plane's index and supported DRM formats.
fn build_overlay_plane_caps(
    plane_index: usize,
    formats: Vec<ScanoutFormatModifier>,
) -> OverlayPlaneCaps {
    let supports_alpha = formats.iter().any(|fmt| {
        fourcc_has_alpha(fmt.fourcc)
            || Fourcc::try_from(fmt.fourcc).is_ok_and(|code| {
                matches!(
                    code,
                    Fourcc::Argb8888
                        | Fourcc::Abgr8888
                        | Fourcc::Rgba8888
                        | Fourcc::Bgra8888
                        | Fourcc::Argb2101010
                        | Fourcc::Abgr2101010
                        | Fourcc::Rgba1010102
                        | Fourcc::Bgra1010102
                        | Fourcc::Argb16161616f
                        | Fourcc::Abgr16161616f
                )
            })
    });
    OverlayPlaneCaps {
        plane_index,
        formats,
        supports_alpha,
    }
}

/// Extracts hardware overlay plane handles and [`OverlayPlaneCaps`] from `DrmSurface::planes().overlay`.
fn extract_overlay_planes(planes: &[PlaneInfo]) -> (Vec<plane::Handle>, Vec<OverlayPlaneCaps>) {
    let mut handles = Vec::with_capacity(planes.len());
    let mut caps = Vec::with_capacity(planes.len());
    for (idx, plane_info) in planes.iter().enumerate() {
        let formats = collect_primary_plane_formats(plane_info);
        handles.push(plane_info.handle);
        caps.push(build_overlay_plane_caps(idx, formats));
    }
    (handles, caps)
}

fn query_primary_plane_in_fence_support(drm_surface: &DrmSurface) -> bool {
    if drm_surface.is_legacy() {
        return false;
    }
    let has_syncobj_cap = drm_surface
        .get_driver_capability(DriverCapability::SyncObj)
        .is_ok_and(|val| val != 0);
    if !has_syncobj_cap {
        return false;
    }
    let Ok(props) = drm_surface.get_properties(drm_surface.plane()) else {
        return false;
    };
    let (prop_handles, _) = props.as_props_and_values();
    prop_handles.iter().any(|&handle| {
        drm_surface
            .get_property(handle)
            .ok()
            .and_then(|info| info.name().to_str().ok().map(str::to_owned))
            .is_some_and(|name| name == "IN_FENCE_FD")
    })
}

/// Extracts a Smithay-free [`DrmNodeId`] (`major`, `minor`) from a Smithay [`DrmNode`].
fn drm_node_id_from_drm_node(node: DrmNode) -> DrmNodeId {
    DrmNodeId::new(i64::from(node.major()), i64::from(node.minor()))
}

/// Extracts a Smithay-free [`DrmNodeId`] (`major`, `minor`) from a raw Linux `dev_t` (`st_rdev`).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "pure helper kept alongside drm_node_id_from_drm_node for rdev-based probing and unit tests"
    )
)]
fn drm_node_id_from_rdev(dev_id: u64) -> DrmNodeId {
    DrmNodeId::new(i64::from(dev_major(dev_id)), i64::from(dev_minor(dev_id)))
}

/// Returns the opaque counterpart of an alpha DRM FourCC (e.g. `AR24 -> XR24`, `AB24 -> XB24`).
const fn opaque_fourcc(fourcc: Fourcc) -> Fourcc {
    match fourcc {
        Fourcc::Argb8888 => Fourcc::Xrgb8888,
        Fourcc::Abgr8888 => Fourcc::Xbgr8888,
        other => other,
    }
}

/// Returns the pair of DRM FourCCs sharing the same underlying Vulkan 8-bit format (`B8G8R8A8` or
/// `R8G8B8A8`).
const fn fourcc_family_codes(fourcc: Fourcc) -> [u32; 2] {
    match fourcc {
        Fourcc::Argb8888 | Fourcc::Xrgb8888 => [DRM_FORMAT_XRGB8888, DRM_FORMAT_ARGB8888],
        Fourcc::Abgr8888 | Fourcc::Xbgr8888 => [DRM_FORMAT_XBGR8888, DRM_FORMAT_ABGR8888],
        other => [other as u32, other as u32],
    }
}

/// Pure DRM/GBM scanout swapchain format and modifier negotiation across KMS primary plane
/// capabilities and Vulkan renderable `(fourcc, modifier)` pairs.
fn negotiate_scanout_format(
    primary_plane_formats: &[ScanoutFormatModifier],
    vulkan_modifiers: &[DrmFormatModifier],
    supports_dmabuf_export: bool,
) -> ScanoutFormatSelection {
    if !supports_dmabuf_export {
        for fourcc in PREFERRED_SCANOUT_FOURCCS {
            let code = fourcc as u32;
            let opaque_code = opaque_fourcc(fourcc) as u32;
            let exact = primary_plane_formats.iter().any(|f| f.fourcc == code);
            let opaque_match = primary_plane_formats
                .iter()
                .any(|f| f.fourcc == opaque_code);
            if exact || opaque_match {
                return ScanoutFormatSelection {
                    fourcc,
                    modifiers: vec![Modifier::Linear, Modifier::Invalid],
                    use_opaque: !exact,
                };
            }
        }
        return ScanoutFormatSelection {
            fourcc: Fourcc::Xrgb8888,
            modifiers: vec![Modifier::Linear, Modifier::Invalid],
            use_opaque: false,
        };
    }

    for fourcc in PREFERRED_SCANOUT_FOURCCS {
        let code = fourcc as u32;
        let opaque_code = opaque_fourcc(fourcc) as u32;
        let family = fourcc_family_codes(fourcc);

        let exact_plane_supported = primary_plane_formats.iter().any(|f| f.fourcc == code);
        let plane_mods: Vec<u64> = {
            let mut mods = Vec::new();
            for f in primary_plane_formats {
                if (f.fourcc == code || f.fourcc == opaque_code) && !mods.contains(&f.modifier) {
                    mods.push(f.modifier);
                }
            }
            mods
        };
        if plane_mods.is_empty() {
            continue;
        }

        let vk_renderable_mods: Vec<u64> = {
            let mut mods = Vec::new();
            for f in vulkan_modifiers {
                if f.renderable && family.contains(&f.fourcc) && !mods.contains(&f.modifier) {
                    mods.push(f.modifier);
                }
            }
            mods
        };
        if vk_renderable_mods.is_empty() {
            continue;
        }

        let mut intersected: Vec<u64> = plane_mods
            .iter()
            .copied()
            .filter(|m| vk_renderable_mods.contains(m))
            .collect();

        // Special case matching Smithay's GbmBufferedSurface: if one side only exposes implicit
        // `DRM_FORMAT_MOD_INVALID` and the other supports explicit `DRM_FORMAT_MOD_LINEAR`, allow
        // implicit GBM allocation.
        if intersected.is_empty() {
            let plane_only_invalid =
                plane_mods.len() == 1 && plane_mods[0] == DRM_FORMAT_MOD_INVALID;
            let vk_has_linear = vk_renderable_mods.contains(&DRM_FORMAT_MOD_LINEAR);
            let vk_only_invalid =
                vk_renderable_mods.len() == 1 && vk_renderable_mods[0] == DRM_FORMAT_MOD_INVALID;
            let plane_has_linear = plane_mods.contains(&DRM_FORMAT_MOD_LINEAR);
            if (plane_only_invalid && vk_has_linear) || (vk_only_invalid && plane_has_linear) {
                intersected.push(DRM_FORMAT_MOD_INVALID);
            }
        }

        if intersected.is_empty() {
            continue;
        }

        // Order explicit tiled/compressed modifiers first, LINEAR second, INVALID last.
        intersected.sort_by_key(|&m| match m {
            DRM_FORMAT_MOD_INVALID => 2_u8,
            DRM_FORMAT_MOD_LINEAR => 1_u8,
            _ => 0_u8,
        });

        return ScanoutFormatSelection {
            fourcc,
            modifiers: intersected.into_iter().map(Modifier::from).collect(),
            use_opaque: !exact_plane_supported,
        };
    }

    ScanoutFormatSelection {
        fourcc: Fourcc::Xrgb8888,
        modifiers: vec![Modifier::Linear, Modifier::Invalid],
        use_opaque: false,
    }
}

/// Pure round-robin slot selector for [`CpuDumbRing`], skipping any slot currently displayed on
/// the CRTC (`busy_a`) or pending the next VBlank flip (`busy_b`).
fn select_free_dumb_slot_index(
    slot_count: usize,
    cursor: usize,
    busy_a: Option<usize>,
    busy_b: Option<usize>,
) -> Option<usize> {
    if slot_count == 0 {
        return None;
    }
    for offset in 0..slot_count {
        let idx = (cursor + offset) % slot_count;
        if busy_a != Some(idx) && busy_b != Some(idx) {
            return Some(idx);
        }
    }
    None
}

fn discover_primary_gpu(seat: &str) -> anyhow::Result<PathBuf> {
    if let Ok(Some(path)) = udev::primary_gpu(seat) {
        return Ok(path);
    }

    let mut cards: Vec<PathBuf> = std::fs::read_dir(Path::new("/dev/dri"))
        .context("failed to inspect /dev/dri for DRM cards")?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("card"))
        })
        .collect();
    cards.sort();
    cards
        .into_iter()
        .next()
        .context("no DRM card found under /dev/dri")
}

fn pick_primary_connector(drm: &DrmDevice) -> anyhow::Result<SelectedConnector> {
    let resources = drm
        .resource_handles()
        .context("failed to query DRM resource handles")?;

    for &conn_handle in resources.connectors() {
        let Ok(conn) = drm.get_connector(conn_handle, false) else {
            continue;
        };
        if conn.state() != connector::State::Connected || conn.modes().is_empty() {
            continue;
        }

        let Some(mode) = select_best_mode(conn.modes()) else {
            continue;
        };

        let Some(crtc_handle) = select_crtc_for_connector(drm, &resources, &conn) else {
            continue;
        };

        let name = format!("{}-{}", conn.interface().as_str(), conn.interface_id());
        let refresh_mhz = mode_refresh_mhz(&mode);
        let (physical_width_mm, physical_height_mm) = conn.size().unwrap_or((0, 0));
        return Ok(SelectedConnector {
            connector: conn_handle,
            crtc: crtc_handle,
            mode,
            available_modes: conn.modes().to_vec(),
            name,
            refresh_mhz,
            physical_width_mm,
            physical_height_mm,
        });
    }

    bail!("no connected DRM output with an available CRTC found")
}

fn select_best_mode(modes: &[Mode]) -> Option<Mode> {
    if let Some(preferred) = modes
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
    {
        return Some(*preferred);
    }

    modes.iter().copied().max_by_key(|m| {
        let (w, h) = m.size();
        (u32::from(w) * u32::from(h), m.vrefresh())
    })
}

fn select_crtc_for_connector(
    drm: &DrmDevice,
    resources: &smithay::reexports::drm::control::ResourceHandles,
    conn: &connector::Info,
) -> Option<crtc::Handle> {
    if let Some(enc_handle) = conn.current_encoder()
        && let Ok(enc) = drm.get_encoder(enc_handle)
        && let Some(crtc_handle) = enc.crtc()
    {
        return Some(crtc_handle);
    }

    for &enc_handle in conn.encoders() {
        if let Ok(enc) = drm.get_encoder(enc_handle)
            && let Some(&crtc_handle) = resources.filter_crtcs(enc.possible_crtcs()).first()
        {
            return Some(crtc_handle);
        }
    }

    None
}

fn mode_refresh_mhz(mode: &Mode) -> i32 {
    let htotal = u64::from(mode.hsync().2);
    let vtotal = u64::from(mode.vsync().2);
    let clock_khz = u64::from(mode.clock());
    if htotal > 0 && vtotal > 0 && clock_khz > 0 {
        ((clock_khz * 1_000_000) / (htotal * vtotal)).clamp(1_000, i32::MAX as u64) as i32
    } else {
        i32::try_from(mode.vrefresh()).unwrap_or(60).max(1) * 1_000
    }
}

fn find_matching_drm_mode(
    modes: &[Mode],
    width: u32,
    height: u32,
    refresh_mhz: Option<u32>,
) -> Option<Mode> {
    let matching: Vec<Mode> = modes
        .iter()
        .copied()
        .filter(|m| {
            let (w, h) = m.size();
            u32::from(w) == width && u32::from(h) == height
        })
        .collect();
    if matching.is_empty() {
        return None;
    }
    if let Some(target_mhz) = refresh_mhz {
        let target = i64::from(target_mhz);
        matching
            .into_iter()
            .min_by_key(|m| (i64::from(mode_refresh_mhz(m)) - target).abs())
    } else {
        matching.into_iter().max_by_key(mode_refresh_mhz)
    }
}

fn apply_drm_output_change(rt: &mut DrmRuntime, change: &PendingOutputChange) {
    let target_mode = find_matching_drm_mode(
        &rt.available_modes,
        change.width,
        change.height,
        Some(change.refresh_mhz),
    );
    let mut mode_switched = false;
    match target_mode {
        Some(new_mode) if new_mode != rt.current_mode => match rt.drm_surface.use_mode(new_mode) {
            Ok(()) => {
                rt.current_mode = new_mode;
                mode_switched = true;
            }
            Err(err) => {
                warn!(error = %err, "failed to switch DRM display mode; keeping current mode");
            }
        },
        Some(_) => {}
        None => {
            warn!(
                width = change.width,
                height = change.height,
                refresh_mhz = change.refresh_mhz,
                "requested DRM mode unavailable; keeping current mode"
            );
        }
    }

    let (phys_w, phys_h) = rt.current_mode.size();
    let actual_w = u32::from(phys_w);
    let actual_h = u32::from(phys_h);
    let actual_refresh =
        u32::try_from(mode_refresh_mhz(&rt.current_mode).max(1_000)).unwrap_or(change.refresh_mhz);
    let scale = f64::from(change.scale_120.max(60)) / 120.0;

    // Reconcile `primary_output_info`, Wayland/core logical geometry, and shell snapshots whenever
    // the actual hardware mode differs from the optimistically requested dimensions or refresh rate.
    if let Some(current_info) = rt.state.primary_output_info().cloned()
        && (current_info.width != actual_w
            || current_info.height != actual_h
            || current_info.refresh_mhz != actual_refresh)
    {
        let mut reconciled = current_info;
        reconciled.width = actual_w;
        reconciled.height = actual_h;
        reconciled.refresh_mhz = actual_refresh;
        rt.state.configure_primary_output(reconciled);
    }

    let new_output_size = Size::new(i32::from(phys_w), i32::from(phys_h));
    let size_changed = rt.output_size != new_output_size;
    rt.last_frame_direct_scanout = false;
    if mode_switched || size_changed {
        rt.output_size = new_output_size;
        rt.gbm_swapchain.resize(actual_w, actual_h);
        rt.gbm_swapchain.reset_buffers();
        rt.scanout_swapchain.clear();
        rt.cpu_dumb_ring.clear();
        rt.overlay_fb_cache.clear();
        // Preserve `rt.active_overlay_planes` so the upcoming modeset atomic commit explicitly
        // disables any previously active overlay planes on the CRTC.
        rt.hw_cursor.reinitialize();
        rt.current_frame = None;
        rt.pending_frame = None;
        rt.vblank_pending = false;
        rt.first_frame = true;
    }
    rt.state.pointer_location = rt.state.clamp_pointer(rt.state.pointer_location);
    rt.hw_cursor
        .sync_for_state(&rt.state, rt.scene.ssd_hover.cursor_icon());
    rt.last_night_light_sync = None;
    sync_drm_night_light(rt);
    rt.needs_redraw = true;
    info!(
        connector = %change.name,
        width = phys_w,
        height = phys_h,
        refresh_mhz = rt
            .state
            .primary_output_info()
            .map_or(actual_refresh, |info| info.refresh_mhz),
        scale,
        transform = change.transform,
        mode_switched,
        "applied live DRM monitor settings"
    );
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroU32, time::Duration};

    use kylver_gpu::{
        ClientBufferId, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID,
        DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DrmFormatModifier,
        DrmNodeId, HardwareCursorCaps, OverlayPlaneCaps, ScanoutFormatModifier,
    };
    use smithay::{
        backend::allocator::{Fourcc, Modifier},
        input::pointer::{CursorIcon, CursorImageStatus},
        reexports::{
            drm::control::{framebuffer, plane},
            rustix::fs::makedev,
        },
    };

    use super::{
        AtomicCursorPlaneTracker, ClientFramebufferCache, HardwareCursorPlan, HardwareCursorSource,
        ScanoutFormatSelection, build_atomic_cursor_plane_state, build_overlay_plane_caps,
        classify_cursor_status, collect_composited_explicit_sync_points, cursor_plane_origin,
        drm_frame_interval, drm_node_id_from_rdev, negotiate_scanout_format,
        pack_rgba_to_argb8888_cursor, plan_hardware_cursor, select_free_dumb_slot_index,
    };
    use crate::backend::scene::{CURSOR_HEIGHT, CURSOR_WIDTH, default_cursor_rgba};

    #[test]
    fn drm_node_id_extraction_decodes_primary_and_render_rdevs() {
        let card0 = makedev(226, 0);
        assert_eq!(drm_node_id_from_rdev(card0), DrmNodeId::new(226, 0));

        let render128 = makedev(226, 128);
        assert_eq!(drm_node_id_from_rdev(render128), DrmNodeId::new(226, 128));

        let card1 = makedev(226, 1);
        assert_eq!(drm_node_id_from_rdev(card1), DrmNodeId::new(226, 1));
    }

    #[test]
    fn negotiate_scanout_format_intersects_plane_and_vulkan_renderable_modifiers() {
        let tiled_mod: u64 = 0x0200_0000_0000_0001;
        let sample_only_mod: u64 = 0x0200_0000_0000_0002;

        let plane_formats = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, tiled_mod),
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, sample_only_mod),
        ];
        let vulkan_mods = vec![
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: tiled_mod,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: sample_only_mod,
                sampleable: true,
                renderable: false,
            },
        ];

        let selected = negotiate_scanout_format(&plane_formats, &vulkan_mods, true);
        assert_eq!(
            selected,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xrgb8888,
                // Explicit tiled modifier must sort ahead of LINEAR; non-renderable modifier
                // must be excluded.
                modifiers: vec![Modifier::from(tiled_mod), Modifier::Linear],
                use_opaque: false,
            }
        );
    }

    #[test]
    fn negotiate_scanout_format_handles_implicit_and_software_fallbacks() {
        // Plane exposes only implicit DRM_FORMAT_MOD_INVALID while Vulkan exposes LINEAR.
        let plane_implicit = vec![ScanoutFormatModifier::new(
            DRM_FORMAT_XBGR8888,
            DRM_FORMAT_MOD_INVALID,
        )];
        let vk_linear = vec![DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        }];
        let selected_implicit = negotiate_scanout_format(&plane_implicit, &vk_linear, true);
        assert_eq!(
            selected_implicit,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xbgr8888,
                modifiers: vec![Modifier::Invalid],
                use_opaque: false,
            }
        );

        // Software Vulkan (`supports_dmabuf_export = false`) selects first supported FourCC with
        // Linear/Invalid fallback even when Vulkan modifier list is empty.
        let plane_argb = vec![ScanoutFormatModifier::new(
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )];
        let selected_sw = negotiate_scanout_format(&plane_argb, &[], false);
        assert_eq!(
            selected_sw,
            ScanoutFormatSelection {
                fourcc: Fourcc::Argb8888,
                modifiers: vec![Modifier::Linear, Modifier::Invalid],
                use_opaque: false,
            }
        );

        // Empty plane format table degrades cleanly to Xrgb8888 Linear/Invalid.
        let selected_empty = negotiate_scanout_format(&[], &[], true);
        assert_eq!(
            selected_empty,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xrgb8888,
                modifiers: vec![Modifier::Linear, Modifier::Invalid],
                use_opaque: false,
            }
        );
    }

    #[test]
    fn client_framebuffer_cache_evicts_by_unified_buffer_id_and_enforces_lru_cap() {
        let mut cache: ClientFramebufferCache<u32> = ClientFramebufferCache::new(3);
        assert!(cache.is_empty());

        cache.insert(ClientBufferId(10), None, 1001);
        cache.insert(ClientBufferId(20), None, 1002);
        cache.insert(ClientBufferId(30), None, 1003);
        assert_eq!(cache.len(), 3);

        // Touch entry 10 so entry 20 becomes LRU.
        assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));

        // Inserting a 4th entry must evict LRU entry 20.
        cache.insert(ClientBufferId(40), None, 1004);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(ClientBufferId(20)), None);
        assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));
        assert_eq!(cache.get(ClientBufferId(30)), Some(&1003));
        assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

        // Evicting by unified ClientBufferId removes matching entries cleanly.
        cache.evict(&[ClientBufferId(30), ClientBufferId(999)]);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));
        assert_eq!(cache.get(ClientBufferId(30)), None);
        assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

        cache.evict(&[ClientBufferId(10)]);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(ClientBufferId(10)), None);
        assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn select_free_dumb_slot_index_skips_active_and_pending_vblank_slots() {
        assert_eq!(select_free_dumb_slot_index(3, 0, Some(0), Some(1)), Some(2));
        assert_eq!(select_free_dumb_slot_index(3, 1, Some(1), Some(2)), Some(0));
        assert_eq!(select_free_dumb_slot_index(2, 0, Some(0), Some(1)), None);
        assert_eq!(select_free_dumb_slot_index(0, 0, None, None), None);
    }

    #[test]
    fn drm_frame_interval_matches_refresh_rate_and_clamps_floor() {
        let hz_60 = drm_frame_interval(60_000);
        assert_eq!(hz_60, Duration::from_micros(16_666));

        let hz_144 = drm_frame_interval(144_050);
        assert_eq!(hz_144, Duration::from_micros(6_942));

        // Zero or tiny refresh rate clamps cleanly to 1 Hz (never divides by zero).
        let clamped = drm_frame_interval(0);
        assert_eq!(clamped, Duration::from_secs(1));
    }

    #[test]
    fn argb8888_cursor_packing_bounds_default_sprite_in_64x64_with_transparent_surround() {
        let sprite = default_cursor_rgba();
        let src_w = u32::try_from(CURSOR_WIDTH).expect("positive cursor width");
        let src_h = u32::try_from(CURSOR_HEIGHT).expect("positive cursor height");
        let dst_w = 64_u32;
        let dst_h = 64_u32;
        // Include extra row padding (stride = 320 > 64 * 4 = 256) to verify pitch handling.
        let dst_pitch = 320_u32;
        let mut dst = vec![0xAA_u8; (dst_pitch * dst_h) as usize];

        pack_rgba_to_argb8888_cursor(&sprite, src_w, src_h, &mut dst, dst_w, dst_h, dst_pitch)
            .expect("pack default 16x22 pointer sprite into 64x64 ARGB8888 cursor buffer");

        // Top-left pixel (0, 0) of default cursor is the dark outline RGBA(11, 14, 20, 255) ->
        // little-endian ARGB8888 [B=20, G=14, R=11, A=255].
        assert_eq!(&dst[0..4], &[20, 14, 11, 255]);

        // Every pixel strictly outside the 16x22 sprite bounds inside the 64x64 buffer must be
        // cleared to fully transparent [0, 0, 0, 0].
        for y in 0..dst_h {
            for x in 0..dst_w {
                if x >= src_w || y >= src_h {
                    let off = (y * dst_pitch + x * 4) as usize;
                    assert_eq!(
                        &dst[off..off + 4],
                        &[0, 0, 0, 0],
                        "pixel ({x}, {y}) outside {src_w}x{src_h} sprite must be transparent"
                    );
                }
            }
        }

        // Verify premultiplied RGBA -> ARGB8888 conversion on semi-transparent pixels.
        let semi_rgba = [255_u8, 100, 50, 128];
        let mut small_dst = vec![0xFF_u8; 4 * 4 * 4];
        pack_rgba_to_argb8888_cursor(&semi_rgba, 1, 1, &mut small_dst, 4, 4, 16)
            .expect("pack semi-transparent 1x1 pixel");
        let expected_r = ((255_u16 * 128 + 127) / 255) as u8;
        let expected_g = ((100_u16 * 128 + 127) / 255) as u8;
        let expected_b = ((50_u16 * 128 + 127) / 255) as u8;
        assert_eq!(&small_dst[0..4], &[expected_b, expected_g, expected_r, 128]);
        assert_eq!(&small_dst[4..8], &[0, 0, 0, 0]);

        // Oversized sprite exceeding 64x64 cursor buffer must fail cleanly without panic.
        let oversized = vec![0_u8; (65 * 16 * 4) as usize];
        assert!(
            pack_rgba_to_argb8888_cursor(&oversized, 65, 16, &mut dst, dst_w, dst_h, dst_pitch)
                .is_err()
        );
    }

    #[test]
    fn hardware_cursor_policy_handles_default_named_hidden_and_surface_fallback() {
        let caps = HardwareCursorCaps {
            max_width: 64,
            max_height: 64,
            supports_argb8888: true,
        };

        // 1. Default / Named cursor -> uses hardware cursor plane with exact sprite hotspot.
        let default_status = CursorImageStatus::default_named();
        let default_src = classify_cursor_status(&default_status, false, false, None, None);
        assert_eq!(
            default_src,
            HardwareCursorSource::DefaultOrNamed {
                width: 16,
                height: 22,
                hotspot_x: 0,
                hotspot_y: 0,
            }
        );
        assert_eq!(
            plan_hardware_cursor(&caps, true, default_src, (640, 360)),
            HardwareCursorPlan::UseHardware {
                x: 640,
                y: 360,
                hotspot_x: 0,
                hotspot_y: 0,
            }
        );

        let named_pointer = CursorImageStatus::Named(CursorIcon::Pointer);
        let named_src =
            classify_cursor_status(&named_pointer, false, false, Some((24, 24, 7, 5)), None);
        assert_eq!(
            plan_hardware_cursor(&caps, true, named_src, (100, 200)),
            HardwareCursorPlan::UseHardware {
                x: 100,
                y: 200,
                hotspot_x: 7,
                hotspot_y: 5,
            }
        );

        // 2. Hidden cursor (or locked pointer) -> hides hardware cursor plane cleanly.
        let hidden_src =
            classify_cursor_status(&CursorImageStatus::Hidden, false, false, None, None);
        assert_eq!(hidden_src, HardwareCursorSource::Hidden);
        assert_eq!(
            plan_hardware_cursor(&caps, true, hidden_src, (640, 360)),
            HardwareCursorPlan::HideHardware
        );
        let locked_src = classify_cursor_status(&default_status, false, true, None, None);
        assert_eq!(
            plan_hardware_cursor(&caps, true, locked_src, (640, 360)),
            HardwareCursorPlan::HideHardware
        );

        // Visible shell launcher/overlay overrides hidden/locked cursor back to default HW cursor.
        let forced_default_src =
            classify_cursor_status(&CursorImageStatus::Hidden, true, true, None, None);
        assert_eq!(
            plan_hardware_cursor(&caps, true, forced_default_src, (320, 240)),
            HardwareCursorPlan::UseHardware {
                x: 320,
                y: 240,
                hotspot_x: 0,
                hotspot_y: 0,
            }
        );

        // 3. Custom Wayland Surface exceeding hardware cursor size -> FallbackSoftware.
        let oversized_surface = HardwareCursorSource::Surface {
            width: 128,
            height: 128,
            hotspot_x: 4,
            hotspot_y: 4,
            is_argb8888: true,
            can_upload_to_dumb: true,
        };
        assert_eq!(
            plan_hardware_cursor(&caps, true, oversized_surface, (500, 500)),
            HardwareCursorPlan::FallbackSoftware
        );

        // Unuploadable custom Surface (e.g. client DMA-BUF / subsurface tree) -> FallbackSoftware.
        let client_surface_fallback = HardwareCursorSource::Surface {
            width: 32,
            height: 32,
            hotspot_x: 2,
            hotspot_y: 2,
            is_argb8888: true,
            can_upload_to_dumb: false,
        };
        assert_eq!(
            plan_hardware_cursor(&caps, true, client_surface_fallback, (500, 500)),
            HardwareCursorPlan::FallbackSoftware
        );

        // Uploadable in-bounds ARGB8888 Surface -> UseHardware with surface hotspot.
        let uploadable_surface = HardwareCursorSource::Surface {
            width: 32,
            height: 32,
            hotspot_x: 4,
            hotspot_y: 6,
            is_argb8888: true,
            can_upload_to_dumb: true,
        };
        assert_eq!(
            plan_hardware_cursor(&caps, true, uploadable_surface, (500, 500)),
            HardwareCursorPlan::UseHardware {
                x: 500,
                y: 500,
                hotspot_x: 4,
                hotspot_y: 6,
            }
        );

        // 4. Hardware cursor unavailable (after DRM error) -> FallbackSoftware.
        assert_eq!(
            plan_hardware_cursor(&caps, false, default_src, (640, 360)),
            HardwareCursorPlan::FallbackSoftware
        );
    }

    #[test]
    fn overlay_plane_caps_extraction_detects_alpha_and_opaque_only_planes() {
        let alpha_formats = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
        ];
        let alpha_plane = build_overlay_plane_caps(0, alpha_formats.clone());
        assert_eq!(
            alpha_plane,
            OverlayPlaneCaps {
                plane_index: 0,
                formats: alpha_formats,
                supports_alpha: true,
            }
        );

        let opaque_formats = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
        ];
        let opaque_plane = build_overlay_plane_caps(1, opaque_formats.clone());
        assert_eq!(
            opaque_plane,
            OverlayPlaneCaps {
                plane_index: 1,
                formats: opaque_formats,
                supports_alpha: false,
            }
        );
    }

    #[test]
    fn atomic_cursor_error_fallback_emits_disable_plane_state_until_commit_applied() {
        let cursor_handle = plane::Handle::from(NonZeroU32::new(41).expect("non-zero plane"));
        let cursor_fb = framebuffer::Handle::from(NonZeroU32::new(77).expect("non-zero fb"));
        let mut tracker = AtomicCursorPlaneTracker::default();
        tracker.mark_ready();
        tracker.set_active(true);

        // Initial active commit attaches the cursor plane at `(pos - hotspot)`.
        let active_state = build_atomic_cursor_plane_state(
            tracker,
            cursor_handle,
            Some((cursor_fb, 64, 64)),
            (200, 150),
            (4, 6),
        )
        .expect("active cursor must produce PlaneState");
        let cfg = active_state.config.expect("active cursor config");
        assert_eq!(cfg.dst.loc.x, 196);
        assert_eq!(cfg.dst.loc.y, 144);
        assert_eq!(cursor_plane_origin((200, 150), (4, 6)), (196, 144));
        tracker.mark_atomic_commit_applied();
        assert!(tracker.plane_attached);

        // On atomic cursor error, `disable_after_atomic_error` disables HW cursor availability
        // while keeping `plane_attached == true` so the next atomic commit emits `config: None`.
        tracker.disable_after_atomic_error();
        assert!(!tracker.is_active());
        assert!(tracker.plane_attached);

        let disable_state = build_atomic_cursor_plane_state(
            tracker,
            cursor_handle,
            Some((cursor_fb, 64, 64)),
            (200, 150),
            (4, 6),
        )
        .expect("error fallback must still emit a disable PlaneState to prevent double cursors");
        assert_eq!(disable_state.handle, cursor_handle);
        assert!(disable_state.config.is_none());

        // Only after KMS accepts the disable commit does `plane_attached` clear.
        tracker.mark_atomic_commit_applied();
        assert!(!tracker.plane_attached);
        assert!(
            build_atomic_cursor_plane_state(
                tracker,
                cursor_handle,
                Some((cursor_fb, 64, 64)),
                (200, 150),
                (4, 6),
            )
            .is_none()
        );
    }

    #[test]
    fn collect_composited_explicit_sync_points_traverses_window_subsurfaces_and_cursor_without_deadlock()
     {
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_compositor::{self, WlCompositor},
                wl_registry::{self, WlRegistry},
                wl_subcompositor::{self, WlSubcompositor},
                wl_subsurface::{self, WlSubsurface},
                wl_surface::{self, WlSurface as ClientWlSurface},
            },
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        use crate::state::{ClientState, KylverState};

        #[derive(Default)]
        struct TestClient {
            compositor: Option<WlCompositor>,
            subcompositor: Option<WlSubcompositor>,
            wm_base: Option<XdgWmBase>,
        }

        impl Dispatch<WlRegistry, ()> for TestClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _conn: &Connection,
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
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "wl_subcompositor" => {
                            state.subcompositor = Some(registry.bind::<WlSubcompositor, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind::<XdgWmBase, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }

        impl Dispatch<WlCompositor, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlSubcompositor, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlSubcompositor,
                _: wl_subcompositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<ClientWlSurface, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlSubsurface, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlSubsurface,
                _: wl_subsurface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<XdgWmBase, ()> for TestClient {
            fn event(
                _: &mut Self,
                wm_base: &XdgWmBase,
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

        impl Dispatch<XdgSurface, ()> for TestClient {
            fn event(
                _: &mut Self,
                surface: &XdgSurface,
                event: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    surface.ack_configure(serial);
                }
            }
        }

        impl Dispatch<XdgToplevel, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-drm-syncobj-test".to_owned(),
            Size::new(1920, 1080),
            true,
            None,
            None,
            None,
        )
        .expect("create KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert test Wayland client");

        let conn = Connection::from_socket(client_sock).expect("client Connection");
        let mut queue = conn.new_event_queue::<TestClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = TestClient::default();

        for _ in 0..8 {
            conn.flush().expect("client flush");
            display
                .dispatch_clients(&mut state)
                .expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue
                .dispatch_pending(&mut client)
                .expect("client dispatch");
            if client.compositor.is_some()
                && client.subcompositor.is_some()
                && client.wm_base.is_some()
            {
                break;
            }
        }

        let compositor = client.compositor.as_ref().expect("wl_compositor bound");
        let subcompositor = client
            .subcompositor
            .as_ref()
            .expect("wl_subcompositor bound");
        let wm_base = client.wm_base.as_ref().expect("xdg_wm_base bound");

        let root_surface = compositor.create_surface(&qh, ());
        let child_surface = compositor.create_surface(&qh, ());
        let _subsurface = subcompositor.get_subsurface(&child_surface, &root_surface, &qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&root_surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        child_surface.commit();
        root_surface.commit();

        for _ in 0..4 {
            conn.flush().expect("client flush");
            display
                .dispatch_clients(&mut state)
                .expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue
                .dispatch_pending(&mut client)
                .expect("client dispatch");
        }

        assert_eq!(
            state.windows.len(),
            1,
            "client xdg_toplevel must be registered before collecting DRM sync points"
        );
        let server_surface = state
            .windows
            .values()
            .next()
            .and_then(|win| win.wl_surface())
            .expect("mapped toplevel server WlSurface");
        state.cursor_status = CursorImageStatus::Surface(server_surface);

        // Must traverse the window root surface, its child subsurface, and the cursor surface
        // without re-entering Smithay's per-surface `SurfaceData` mutex.
        let points = collect_composited_explicit_sync_points(&state);
        assert!(points.is_empty());
    }
}
