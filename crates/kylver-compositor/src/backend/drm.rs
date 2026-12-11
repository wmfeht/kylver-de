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
    collections::HashSet,
    os::fd::{AsFd, BorrowedFd},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use kylver_core::{Action, Size, WindowId, WindowPose};
use kylver_gpu::{
    AcquireSyncHandle, ClientBufferId, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    DirectScanoutDecision, DirectScanoutFallbackReason, DmabufPlaneDesc, DrmFormatModifier,
    DrmNodeId, ExplicitSyncPool, GpuError, MAX_DMABUF_PLANES, MemfdPanelHost, OutputScanoutCaps,
    OutputTransform, ScanoutCpuFallback, ScanoutDmabufDesc, ScanoutFormatModifier,
    ScanoutSwapchain, VulkanHostContext, copy_packed_pixels_to_strided, encode_scanout_acquire,
    encode_scanout_release,
};
use kylver_protocol::{
    ipc::{OutputModeSummary, OutputSummary},
    wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};
use smithay::{
    backend::{
        allocator::{
            Buffer as AllocatorBuffer, Fourcc, Modifier, Slot, Swapchain,
            dmabuf::{AsDmabuf, Dmabuf},
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, DrmSurface, NodeType, PlaneConfig,
            PlaneInfo, PlaneState,
            exporter::{ExportBuffer, ExportFramebuffer, gbm::GbmFramebufferExporter},
            gbm::GbmFramebuffer,
        },
        input::{ButtonState, InputEvent, PointerButtonEvent},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::utils::{Buffer as RendererBuffer, with_renderer_surface_state},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev,
    },
    desktop::{PopupManager, WindowSurfaceType, utils::under_from_surface_tree},
    input::pointer::CursorImageStatus,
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
                dumbbuffer::DumbBuffer, framebuffer,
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
    utils::{DeviceFd, IsAlive, Logical, Point, Rectangle, Transform},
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
    CompositorConfig, SdNotifyGuard,
    backend::scene::{StageBRenderOptions, StageBSceneHost},
    dbus::DbusBridge,
    ipc::{IpcServer, resolve_control_socket_path},
    monitors::{
        MonitorConfigStore, PendingOutputChange, is_internal_connector, logical_output_size,
    },
    shell_protocol::spawn_trusted_shell,
    ssd_input::{SsdPointerOutcome, route_ssd_button_press_with_policy},
    state::{ClientState, KylverState},
    syncobj::{
        PendingReleaseSyncQueue, ReleaseSyncOutcome, SurfaceSyncPoints, surface_sync_points,
        take_surface_sync_points,
    },
    xwayland::{ManagedWindow, XWaylandHost},
};

/// Maximum number of client DMA-BUF framebuffers cached for zero-copy Direct Scanout.
const MAX_CLIENT_FB_CACHE_ENTRIES: usize = 32;

/// Number of KMS dumb buffers allocated for the software-Vulkan CPU fallback ring.
const CPU_DUMB_SLOT_COUNT: usize = 3;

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
    drm_surface: DrmSurface,
    render_node: DrmNode,
    crtc: crtc::Handle,
    output_size: Size,
    available_modes: Vec<Mode>,
    current_mode: Mode,
    primary_plane_formats: Vec<ScanoutFormatModifier>,
    supports_in_fence: bool,
    scanout_config: ScanoutFormatSelection,
    gbm_swapchain: Swapchain<GbmAllocator<DrmDeviceFd>>,
    exporter: GbmFramebufferExporter<DrmDeviceFd>,
    client_fb_cache: ClientFramebufferCache<Arc<GbmFramebuffer>>,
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
        "initialized Stage B VulkanHostContext for bare-metal DRM backend"
    );

    let panel_host = MemfdPanelHost::new_internal_texture(vulkan_ctx);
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
    let exporter = GbmFramebufferExporter::new(gbm, Some(render_node));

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
                rt.libinput_context.suspend();
                rt.drm.pause();
                rt.session_active = false;
                rt.vblank_pending = false;
                rt.last_frame_direct_scanout = false;
                rt.consumed_ssd_buttons.clear();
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
                rt.scanout_swapchain.clear();
                rt.gbm_swapchain.reset_buffers();
                rt.client_fb_cache.clear();
                rt.cpu_dumb_ring.clear();
                let _ = rt.state.update_drm_syncobj_device(rt.drm_fd.clone());
                rt.session_active = true;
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
                rt.state.send_frame_callbacks();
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

    if let Some(path) = config.ready_file.as_deref() {
        crate::write_ready_file(path, &socket_name)?;
    }

    let mut _shell_child = None;
    if config.spawn_shell {
        match spawn_trusted_shell(&display.handle(), None, &socket_name) {
            Ok((_client, child)) => {
                _shell_child = Some(child);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to spawn trusted kylver-shell on DRM; continuing without shell chrome"
                );
            }
        }
    }

    info!(
        wayland_display = %socket_name,
        control_socket = ?ipc_server.as_ref().map(IpcServer::socket_path),
        connector = %selected.name,
        width = output_size.width,
        height = output_size.height,
        dmabuf_advertised,
        ?syncobj_status,
        active_layout = %state.layout_registry.active_id(),
        luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
        workflows = ?state.workflow_registry.loaded_ids(),
        "kylver Stage B Vulkan DRM compositor started (Ctrl+Alt+F1..F12: switch VT, Mod+Return: terminal, Mod+1..5: workspaces, Mod+W: close, Mod+Shift+E: quit)"
    );
    crate::spawn_initial_command(&config.spawn_command, &socket_name);
    let _sd_notify =
        SdNotifyGuard::notify_ready(&format!("kylver DRM compositor listening on {socket_name}"));

    let mut rt = DrmRuntime {
        state,
        display_handle: display.handle(),
        loop_handle: handle.clone(),
        session,
        libinput_context,
        drm,
        drm_fd,
        drm_surface,
        render_node,
        crtc: selected.crtc,
        output_size,
        available_modes: selected.available_modes,
        current_mode: selected.mode,
        primary_plane_formats,
        supports_in_fence,
        scanout_config,
        gbm_swapchain,
        exporter,
        client_fb_cache: ClientFramebufferCache::new(MAX_CLIENT_FB_CACHE_ENTRIES),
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
    };

    let mut clients = Vec::new();
    let mut animating = false;

    while !rt.state.should_quit {
        let pending_panel_work =
            rt.state.shell.has_pending_commits() && !rt.last_frame_direct_scanout;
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
        if rt.session_active && !rt.vblank_pending && rt.state.has_pending_frame_callbacks() {
            let interval = drm_frame_interval(rt.state.output_info.refresh_mhz);
            let remaining = interval.saturating_sub(rt.last_client_frame_cb.elapsed());
            wait_timeout = wait_timeout.min(remaining);
        }

        event_loop
            .dispatch(Some(wait_timeout), &mut rt)
            .context("DRM calloop dispatch failed")?;

        if rt.state.should_quit {
            break;
        }

        while let Some(stream) = listener.accept().context("Wayland socket accept failed")? {
            match display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
            {
                Ok(client) => clients.push(client),
                Err(err) => warn!(error = %err, "failed to insert Wayland client"),
            }
        }

        display
            .dispatch_clients(&mut rt.state)
            .context("Wayland client dispatch failed")?;
        register_pending_syncobj_sources(&mut rt);

        if let Some(ref mut xw) = xwayland {
            xw.dispatch(&mut rt.state);
        }

        if let Some(ref mut srv) = rt.ipc_server
            && srv.poll(&mut rt.state)
        {
            rt.needs_redraw = true;
        }

        if rt.dbus_bridge.poll(&mut rt.state) {
            rt.needs_redraw = true;
        }

        rt.state.poll_plugin_reloads();
        let _ = rt.state.poll_capture_completions();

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

            let pending_panel_render =
                rt.state.shell.has_pending_commits() && !rt.last_frame_direct_scanout;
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
            } else if rt.state.capture.has_work_due()
                || rt.scene.capture_readback.in_flight_count() > 0
            {
                rt.state
                    .process_wgpu_captures(&mut rt.scene, &mut rt.panel_host, None, true);
            }

            // If no DRM pageflip was queued (e.g. empty damage or render error), release any
            // deferred panel/rune-surface `frame_done` acknowledgements immediately and pace
            // pending Wayland client `wl_surface.frame` callbacks to monitor refresh so
            // empty-damage commits never stall client animations.
            if !rt.vblank_pending {
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
                if rt.state.has_pending_frame_callbacks()
                    && rt.last_client_frame_cb.elapsed()
                        >= drm_frame_interval(rt.state.output_info.refresh_mhz)
                {
                    rt.state.send_frame_callbacks();
                    rt.last_client_frame_cb = Instant::now();
                }
            }
        } else if !rt.session_active {
            // While switched away to another VT, never leave `kylver-shell` blocked on pending
            // commits or deferred `frame_done` acknowledgements.
            rt.state.ack_headless_shell_frames();
            rt.state.shell.flush_frame_dones();
            rt.state.rune_surfaces.flush_frame_dones();
        }

        display
            .flush_clients()
            .context("Wayland client flush failed")?;
    }

    rt.pending_release_syncs.signal_all_and_clear();
    info!(wayland_display = %socket_name, "kylver Stage B DRM compositor exited");
    Ok(())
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

fn render_drm_frame(rt: &mut DrmRuntime) {
    if rt.panel_host.gpu_lost() {
        recover_drm_gpu_lost(rt);
    }

    // 1. Reclaim completed explicit sync handles, poll pending release sync watchers, and drain
    //    evicted client buffer IDs before planning the frame. `KylverState`, `StageBSceneHost`,
    //    and `ClientFramebufferCache` all share one unified `ClientBufferId` namespace.
    let _ = rt.explicit_sync.reclaim_completed(rt.panel_host.context());
    let _ = rt.pending_release_syncs.poll_completed();

    let evicted = rt.state.take_evicted_client_buffers();
    rt.scene.evict_client_buffers(&evicted);
    rt.client_fb_cache.evict(&evicted);
    let dead_ids = rt.client_fb_cache.prune_dead();
    rt.scene.evict_client_buffers(&dead_ids);

    // 2. Evaluate zero-copy Direct Scanout eligibility.
    let caps = OutputScanoutCaps {
        output_size: rt.output_size,
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: rt.primary_plane_formats.clone(),
        supports_explicit_sync: rt.supports_in_fence && rt.explicit_sync.is_explicit(),
        has_hardware_cursor: false,
        has_ctm_color_override: false,
    };
    let decision = rt.scene.evaluate_output_scanout(&rt.state, &caps);

    // 3. Direct Scanout Fast Path (0 wgpu passes, 0 blur passes, 0 panel passes).
    if let DirectScanoutDecision::DirectScanout {
        window_id,
        buffer_id,
        format,
    } = decision
    {
        match try_direct_scanout_frame(rt, window_id, ClientBufferId(buffer_id), format) {
            Ok(()) => {
                rt.last_frame_direct_scanout = true;
                return;
            }
            Err(fallback_reason) => {
                rt.scene.record_direct_scanout_fallback(fallback_reason);
            }
        }
    }

    // Either Direct Scanout was not eligible or the fast path fell back at runtime; ensure shell
    // panel updates are never suppressed on composited frames.
    rt.last_frame_direct_scanout = false;

    // 4. Composited Path: single-pass Vulkan/wgpu render into pre-imported GBM ScanoutSlot (with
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
) -> Result<(), DirectScanoutFallbackReason> {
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

    let fb_handle: framebuffer::Handle = *fb.as_ref().as_ref();
    if let Err(err) = queue_primary_plane_fb(
        &rt.drm_surface,
        rt.output_size_u32(),
        fb_handle,
        acquire_fence.as_ref().map(AsFd::as_fd),
        rt.first_frame,
    ) {
        debug!(
            ?window_id,
            fb = ?fb_handle,
            error = %err,
            "Direct Scanout DRM queue failed; falling back to compositing on same frame"
        );
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }

    // Consume the snapshotted sync points now that Direct Scanout succeeded so they are never
    // re-waited on a future composited frame.
    let _ = take_surface_sync_points(&wl_surface);

    rt.pending_frame = Some(PresentedFrame::DirectScanout {
        _fb: fb,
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

    let dmabuf = slot.export().map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("GBM slot DMA-BUF export failed: {err}"))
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
    let import_res = import_dmabuf_into_scanout_swapchain(
        &mut rt.scanout_swapchain,
        rt.panel_host.context(),
        slot_key,
        &dmabuf,
    );
    let scanout_slot = match import_res {
        Ok(s) => s,
        Err(GpuError::DeviceLost) => return Err(CompositedFrameError::DeviceLost),
        Err(err) => {
            return Err(CompositedFrameError::FallbackToCpu(format!(
                "ScanoutSwapchain import failed: {err}"
            )));
        }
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

    // Transition scanout image from foreign/KMS ownership to COLOR_ATTACHMENT_OPTIMAL before
    // rendering.
    if let Some(acquire_cmd) = encode_scanout_acquire(rt.panel_host.context(), scanout_slot) {
        let _ = rt.panel_host.context().queue().submit([acquire_cmd]);
    }

    // Single-pass Stage B scene composite (dirty Rune panels + Rune SSD + client surfaces +
    // scissor-clipped frosted-glass blur + cursor).
    let render_res = rt.scene.render_frame_into_view(
        &mut rt.state,
        &mut rt.panel_host,
        scanout_slot.view(),
        Some(scanout_slot.texture()),
        scanout_slot.format(),
        output_u32,
        StageBRenderOptions {
            include_cursor: true,
            exclude_capture_ui: false,
            only_window: None,
        },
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
    // still owned by our Vulkan queue so zero-re-render reuse works cleanly.
    let had_capture_work =
        rt.state.capture.has_work_due() || rt.scene.capture_readback.in_flight_count() > 0;
    if had_capture_work {
        let rendered_target = scanout_slot
            .supports_copy_src()
            .then(|| (scanout_slot.texture(), scanout_slot.format(), output_u32));
        rt.state
            .process_wgpu_captures(&mut rt.scene, &mut rt.panel_host, rendered_target, true);
        if rendered_target.is_some() {
            // Ensure wgpu's layout tracker returns the slot to COLOR_ATTACHMENT_OPTIMAL if a
            // COPY_SRC capture readback transitioned it to TRANSFER_SRC_OPTIMAL.
            restore_color_attachment_layout(rt.panel_host.context(), scanout_slot.view());
        }
    }

    // Release scanout image from COLOR_ATTACHMENT_OPTIMAL -> GENERAL / VK_QUEUE_FAMILY_FOREIGN_EXT
    // for DRM/KMS scanout.
    if let Some(release_cmd) = encode_scanout_release(rt.panel_host.context(), scanout_slot) {
        let _ = rt.panel_host.context().queue().submit([release_cmd]);
    }

    // Bridge compositor release `SYNC_FD` back into each composited client's explicit release
    // timeline point via `PendingReleaseSyncQueue` (non-blocking) before handing off to KMS.
    if let Err(GpuError::DeviceLost) = attach_composited_release_syncs(
        rt.panel_host.context(),
        &mut rt.explicit_sync,
        &mut rt.pending_release_syncs,
        client_syncs,
    ) {
        return Err(CompositedFrameError::DeviceLost);
    }

    // Synchronize GPU writes with KMS scanout: prefer non-blocking explicit `IN_FENCE_FD` export,
    // falling back cleanly to `wgpu::Device::poll(Wait)` when explicit sync is unavailable.
    let in_fence = if rt.supports_in_fence
        && rt.explicit_sync.is_explicit()
        && rt.explicit_sync.supports_fence_sync_fd_export()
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
    } else {
        let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        None
    };

    if let Err(err) = queue_primary_plane_fb(
        &rt.drm_surface,
        output_u32,
        fb_handle,
        in_fence.as_ref().map(AsFd::as_fd),
        rt.first_frame,
    ) {
        return Err(CompositedFrameError::RetryLater(format!(
            "DRM commit/page_flip failed for composited GBM frame: {err}"
        )));
    }

    rt.gbm_swapchain.submitted(&slot);
    rt.pending_frame = Some(PresentedFrame::CompositedGbm { _slot: slot });
    rt.vblank_pending = true;
    rt.first_frame = false;
    rt.needs_redraw = false;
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

    let render_res = rt.scene.render_frame_into_view(
        &mut rt.state,
        &mut rt.panel_host,
        target_view,
        Some(target_tex),
        format,
        (out_w, out_h),
        StageBRenderOptions {
            include_cursor: true,
            exclude_capture_ui: false,
            only_window: None,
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
            true,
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
    attach_composited_release_syncs(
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

    queue_primary_plane_fb(
        &rt.drm_surface,
        (out_w, out_h),
        fb_handle,
        None,
        rt.first_frame,
    )
    .map_err(|err| {
        GpuError::ScanoutTarget(format!(
            "DRM commit/page_flip failed for CPU fallback: {err}"
        ))
    })?;

    rt.pending_frame = Some(PresentedFrame::CompositedDumb { slot_index });
    rt.vblank_pending = true;
    rt.first_frame = false;
    rt.needs_redraw = false;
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
            |surf, _, ()| {
                if visited.insert(surf.id()) {
                    let points = take_surface_sync_points(surf);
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

/// Signals a compositor release semaphore after compositing and attaches the resulting `SYNC_FD` to
/// every client surface's release timeline point via `PendingReleaseSyncQueue` (never blocking).
fn attach_composited_release_syncs(
    ctx: &VulkanHostContext,
    explicit_sync: &mut ExplicitSyncPool,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    client_syncs: Vec<SurfaceSyncPoints>,
) -> Result<(), GpuError> {
    let release_targets: Vec<SurfaceSyncPoints> = client_syncs
        .into_iter()
        .filter(|pts| pts.release_point.is_some())
        .collect();
    if release_targets.is_empty() {
        return Ok(());
    }

    if !explicit_sync.is_explicit() {
        let _ = ctx.device().poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        signal_all_client_releases(&release_targets);
        return Ok(());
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
            return Ok(());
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
            return Ok(());
        }
    };

    let Some(master_fd) = exported_fd else {
        // Already signaled (`fd == -1`); signal all client release points immediately.
        signal_all_client_releases(&release_targets);
        return Ok(());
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

    Ok(())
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
        let win_origin_x = pose.rect.x.round() as i32;
        let win_origin_y = pose.rect.y.round() as i32;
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

fn queue_primary_plane_fb(
    drm_surface: &DrmSurface,
    output_size: (u32, u32),
    fb: framebuffer::Handle,
    fence: Option<BorrowedFd<'_>>,
    first_frame: bool,
) -> Result<(), smithay::backend::drm::DrmError> {
    let size_i32 = (
        i32::try_from(output_size.0).unwrap_or(1),
        i32::try_from(output_size.1).unwrap_or(1),
    );
    let plane_state = PlaneState {
        handle: drm_surface.plane(),
        config: Some(PlaneConfig {
            src: Rectangle::from_size(size_i32.into()).to_f64(),
            dst: Rectangle::from_size(size_i32.into()),
            transform: Transform::Normal,
            alpha: 1.0,
            damage_clips: None,
            fb,
            fence,
        }),
    };

    if first_frame || drm_surface.commit_pending() {
        drm_surface.commit([plane_state], true)
    } else {
        drm_surface.page_flip([plane_state], true)
    }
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

    // Reconcile `output_info`, Wayland/core logical geometry, and shell snapshots whenever the
    // actual hardware mode differs from the optimistically requested dimensions or refresh rate.
    if rt.state.output_info.width != actual_w
        || rt.state.output_info.height != actual_h
        || rt.state.output_info.refresh_mhz != actual_refresh
    {
        let mut reconciled = rt.state.output_info.clone();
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
        rt.current_frame = None;
        rt.pending_frame = None;
        rt.vblank_pending = false;
        rt.first_frame = true;
    }
    rt.state.pointer_location = rt.state.clamp_pointer(rt.state.pointer_location);
    rt.needs_redraw = true;
    info!(
        connector = %change.name,
        width = phys_w,
        height = phys_h,
        refresh_mhz = rt.state.output_info.refresh_mhz,
        scale,
        transform = change.transform,
        mode_switched,
        "applied live DRM monitor settings"
    );
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kylver_gpu::{
        ClientBufferId, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
        DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DrmFormatModifier, DrmNodeId,
        ScanoutFormatModifier,
    };
    use smithay::{
        backend::allocator::{Fourcc, Modifier},
        reexports::rustix::fs::makedev,
    };

    use super::{
        ClientFramebufferCache, ScanoutFormatSelection, drm_frame_interval, drm_node_id_from_rdev,
        negotiate_scanout_format, select_free_dumb_slot_index,
    };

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
}
