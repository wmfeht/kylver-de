//! Shared Smithay Wayland protocol state wired to [`kylver_core`].

use std::{
    collections::HashMap,
    os::unix::io::OwnedFd,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::Instant,
};

use kylver_core::{
    Action, CompositorState as CoreState, Effect, KeyChord, KeyModifiers, Size, SpringConfig,
    SpringReconciler, WindowId, WindowPose,
};
use kylver_gpu::{ClientBufferId, DrmFormatModifier, PanelId, ScanoutFormatModifier};
use kylver_luau::{LayoutPluginRegistry, PluginWatcher, WorkflowContext, WorkflowRegistry};
use kylver_protocol::{
    ipc::{
        CaptureAction, CaptureAudioMode, CaptureEventPayload, CaptureOverlayMode, CaptureTarget,
        CompositorSnapshot, OutputSummary, WindowSummary, WorkspaceSnapshot,
    },
    wayland::server::kylver_shell_manager_v1::{
        KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
    },
};
use kylver_tokens::{ThemeOverride, ThemeSnapshot, ThemeStore, preset_by_name};
use smithay::{
    backend::{
        allocator::{Format, dmabuf::Dmabuf},
        drm::DrmDeviceFd,
        input::{
            AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent,
            KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
        },
        renderer::utils::on_commit_buffer_handler,
    },
    delegate_compositor, delegate_cursor_shape, delegate_data_device, delegate_dmabuf,
    delegate_drm_syncobj, delegate_fractional_scale, delegate_output, delegate_pointer_constraints,
    delegate_primary_selection, delegate_relative_pointer, delegate_seat, delegate_shm,
    delegate_single_pixel_buffer, delegate_viewporter, delegate_xdg_activation,
    delegate_xdg_decoration, delegate_xdg_shell, delegate_xwayland_keyboard_grab,
    delegate_xwayland_shell,
    desktop::{
        PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy,
        find_popup_root_surface, utils::under_from_surface_tree,
    },
    input::{
        Seat, SeatHandler, SeatState,
        keyboard::{FilterResult, KeyboardHandle, ModifiersState, XkbConfig, xkb},
        pointer::{
            AxisFrame, ButtonEvent, CursorImageStatus, Focus, MotionEvent, PointerHandle,
            RelativeMotionEvent,
        },
    },
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::LoopHandle,
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel,
        },
        wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        wayland_server::{
            Client, DisplayHandle, Resource,
            backend::{ClientData, ClientId, DisconnectReason, ObjectId},
            protocol::{
                wl_buffer, wl_data_device_manager::DndAction, wl_data_source::WlDataSource,
                wl_output, wl_seat, wl_surface::WlSurface,
            },
        },
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState,
            SurfaceAttributes, TraversalAction, add_pre_commit_hook, with_states,
            with_surface_tree_downward,
        },
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufFeedback, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_syncobj::{DrmSyncobjHandler, DrmSyncobjState},
        fractional_scale::{
            FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale,
        },
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::{
            PointerConstraint, PointerConstraintsHandler, PointerConstraintsState,
            with_pointer_constraint,
        },
        relative_pointer::RelativePointerManagerState,
        seat::WaylandFocus,
        selection::{
            SelectionHandler, SelectionSource, SelectionTarget,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                default_action_chooser, set_data_device_focus,
            },
            primary_selection::{
                PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
            },
        },
        shell::xdg::{
            PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
            XdgShellState, XdgToplevelSurfaceData,
            decoration::{XdgDecorationHandler, XdgDecorationState},
        },
        shm::{ShmHandler, ShmState},
        single_pixel_buffer::SinglePixelBufferState,
        tablet_manager::TabletSeatHandler,
        viewporter::ViewporterState,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xwayland_keyboard_grab::XWaylandKeyboardGrabState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Surface, X11Wm, XWaylandClientData, xwm::XwmId},
};
use tracing::{debug, info, warn};

use crate::{
    backend::render::SceneRenderState,
    capture::{CaptureActionOutcome, CaptureManager},
    focus::FocusTarget,
    shell_protocol::{ShellProtocolState, panel_layer_rank},
    syncobj::{
        SyncobjInitStatus, build_vulkan_dmabuf_feedback, clear_surface_sync_points,
        evaluate_syncobj_readiness, snapshot_surface_sync_points,
    },
    xwayland::ManagedWindow,
};

pub use crate::syncobj::{SurfaceSyncPoints, vulkan_dmabuf_formats};

/// Minimum number of workspace slots included in [`CompositorSnapshot`] broadcasts.
const MIN_WORKSPACE_SLOTS: u32 = 5;

/// Classification of the `wl_surface::attach` buffer assignment pending on the current commit,
/// recorded in a pre-commit hook before `pending` merges into `current`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum PendingBufferCommitKind {
    #[default]
    None,
    NewBuffer,
    Removed,
}

#[derive(Debug, Default)]
struct PendingCommitBufferFlag {
    kind: Mutex<PendingBufferCommitKind>,
}

/// Active client-supplied drag-and-drop preview surface and accumulated hotspot offset.
#[derive(Debug, Clone)]
pub struct DndIcon {
    /// Drag preview `wl_surface` supplied to `wl_data_device::start_drag`.
    pub surface: WlSurface,
    /// Accumulated surface attach/offset delta relative to the pointer hotspot.
    pub offset: Point<i32, Logical>,
}

/// Per-client Wayland state attached to each connected client.
#[derive(Default)]
pub struct ClientState {
    /// Smithay compositor state tracked per Wayland client.
    pub compositor_state: CompositorClientState,
    /// Whether this Wayland client is the privileged out-of-process `kylver-shell` daemon
    /// allowed to see and bind `kylver_shell_manager_v1`.
    pub is_trusted_shell: bool,
}

impl ClientState {
    /// Constructs a privileged [`ClientState`] for a trusted `kylver-shell` connection.
    #[must_use]
    pub fn trusted_shell() -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
            is_trusted_shell: true,
        }
    }
}

impl ClientData for ClientState {
    fn initialized(&self, client_id: ClientId) {
        debug!(?client_id, "wayland client connected");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        debug!(?client_id, ?reason, "wayland client disconnected");
    }
}

/// Unified Smithay + [`kylver_core`] compositor state shared by nested and headless backends.
pub struct KylverState {
    /// Pure Elm compositor model.
    pub core: CoreState,
    /// Critically damped spring reconciler driving `current_visual_state` toward `DesiredState`.
    pub reconciler: SpringReconciler,
    /// Timestamp of the previous animation tick.
    pub last_tick: Instant,
    /// Timestamp of the previous `.luau` plugin watcher poll.
    last_plugin_poll: Instant,
    /// Sandboxed Luau layout plugin registry (active plugin defaults to `kylver.master`).
    pub layout_registry: LayoutPluginRegistry,
    /// Capability-gated Luau keybind & workflow plugin registry (`kylver.keybinds` by default).
    pub workflow_registry: WorkflowRegistry,
    /// Live `notify` filesystem watcher for `.luau` layout and workflow hot-reloads.
    pub plugin_watcher: Option<PluginWatcher>,
    /// Atomic layered TOML theme store shared with control IPC and `kylver_shell_v1`.
    pub theme_store: ThemeStore,
    /// Privileged `kylver_shell_v1` protocol server state for out-of-process `kylver-shell`.
    pub shell: ShellProtocolState,
    /// Native compositor screen/video capture engine and `zwlr_screencopy_manager_v1` state.
    pub capture: CaptureManager,
    /// Whether this compositor instance is running in `--backend headless` (no GLES context).
    pub headless_mode: bool,
    /// Monotonic revision bumped whenever compositor snapshot state changes (used by D-Bus sync).
    pub state_revision: u64,
    /// Default top strut inset used when no out-of-process `kylver-shell` panels are mounted.
    pub default_top_inset: i32,
    /// Most recent primary output refresh rate in millihertz (for `OutputSummary`).
    pub last_output_refresh_mhz: i32,
    /// Latest keyboard modifier state (used for `Mod+LeftClick` / `Mod+RightClick` grabs).
    pub modifiers: ModifiersState,
    /// Wayland display handle for flushing and globals.
    pub display_handle: DisplayHandle,
    /// Socket name (`WAYLAND_DISPLAY`) bound by this compositor instance.
    pub socket_name: String,
    /// `wl_compositor` / `wl_subcompositor` global state.
    pub compositor_state: CompositorState,
    /// `xdg_wm_base` global state.
    pub xdg_shell_state: XdgShellState,
    /// `zxdg_decoration_manager_v1` global state.
    pub xdg_decoration_state: XdgDecorationState,
    /// `wl_shm` global state.
    pub shm_state: ShmState,
    /// `zwp_linux_dmabuf_v1` global state (enabled by GPU-backed backends).
    pub dmabuf_state: DmabufState,
    /// Active `zwp_linux_dmabuf_v1` global handle, destroyed before re-advertising on GPU reset or
    /// software fallback so clients never observe duplicate globals.
    dmabuf_global: Option<DmabufGlobal>,
    /// `wp_linux_drm_syncobj_manager_v1` explicit synchronization state (enabled when both Vulkan
    /// explicit sync and DRM kernel `syncobj_eventfd` are available).
    pub drm_syncobj_state: Option<DrmSyncobjState>,
    /// `wl_output` / `xdg_output` global state.
    pub output_manager_state: OutputManagerState,
    /// `wl_seat` global state.
    pub seat_state: SeatState<Self>,
    /// `wl_data_device_manager` global state.
    pub data_device_state: DataDeviceState,
    /// `zwp_primary_selection_device_manager_v1` global state (middle-click paste).
    pub primary_selection_state: PrimarySelectionState,
    /// `wp_viewporter` global state (critical for Chromium video/canvas/HiDPI scaling).
    pub viewporter_state: ViewporterState,
    /// `wp_single_pixel_buffer_v1` global state (used heavily by Chromium Ozone solid quads).
    pub single_pixel_buffer_state: SinglePixelBufferState,
    /// `wp_fractional_scale_manager_v1` global state.
    pub fractional_scale_state: FractionalScaleManagerState,
    /// `xdg_activation_v1` global state (focus/link activation across apps).
    pub xdg_activation_state: XdgActivationState,
    /// `wp_cursor_shape_manager_v1` global state.
    pub cursor_shape_state: CursorShapeManagerState,
    /// `zwp_relative_pointer_manager_v1` global state (raw mouse deltas for FPS/3D games).
    pub relative_pointer_state: RelativePointerManagerState,
    /// `zwp_pointer_constraints_v1` global state (pointer lock & confinement for games).
    pub pointer_constraints_state: PointerConstraintsState,
    /// `xwayland_shell_v1` global state associating X11 windows with `wl_surface`s.
    pub xwayland_shell_state: XWaylandShellState,
    /// `zwp_xwayland_keyboard_grab_manager_v1` global state (for X11 games / Steam).
    pub xwayland_keyboard_grab_state: XWaylandKeyboardGrabState,
    /// Active Smithay X11 window manager once XWayland is ready.
    pub xwm: Option<X11Wm>,
    /// Active XWayland `DISPLAY` string (e.g. `":1"`), exported to spawned apps.
    pub xwayland_display: Option<String>,
    /// Wayland client handle belonging to the live `Xwayland` process.
    pub xwayland_client: Option<Client>,
    /// Calloop handle for the XWayland event loop (used by `X11Wm::send_selection`).
    pub xwayland_loop_handle: Option<LoopHandle<'static, Self>>,
    /// Smithay `xdg_popup` tracker, geometry unconstrainer, and grab manager.
    pub popups: PopupManager,
    /// Primary Wayland seat.
    pub seat: Seat<Self>,
    /// Keyboard handle on the primary seat.
    pub keyboard: KeyboardHandle<Self>,
    /// Pointer handle on the primary seat.
    pub pointer: PointerHandle<Self>,
    /// Current client-requested cursor image status (`Default`, `Named`, `Surface`, `Hidden`).
    pub cursor_status: CursorImageStatus,
    /// Whether a client-initiated Wayland drag-and-drop grab is currently active.
    pub dnd_active: bool,
    /// Active drag-and-drop preview icon surface (if supplied by the drag source client).
    pub dnd_icon: Option<DndIcon>,
    /// Primary virtual or nested output.
    pub output: Output,
    /// Map of managed [`WindowId`] to either a Wayland `xdg_toplevel` or X11 `X11Surface`.
    pub windows: HashMap<WindowId, ManagedWindow>,
    /// Reverse lookup from `wl_surface` [`ObjectId`] to [`WindowId`].
    pub surface_to_window: HashMap<ObjectId, WindowId>,
    /// Reverse lookup from X11 window ID (`u32`) to managed [`WindowId`].
    pub x11_to_window: HashMap<u32, WindowId>,
    /// Mapped X11 override-redirect windows (Steam menus, tooltips, popups).
    pub override_redirect_windows: Vec<X11Surface>,
    /// Current logical pointer position.
    pub pointer_location: Point<f64, Logical>,
    /// Compositor start instant for Wayland millisecond timestamps.
    pub start_time: Instant,
    /// Set to `true` when the compositor should exit its event loop.
    pub should_quit: bool,
    /// Set to `true` whenever a Wayland client commits a surface or compositor state changes.
    pub needs_redraw: bool,
    /// Pending Linux virtual terminal switch requested via `Ctrl+Alt+F1..F12`.
    pub pending_vt_switch: Option<i32>,
    /// Whether renderer buffer bookkeeping (`on_commit_buffer_handler`) should run on commits.
    pub track_renderer_buffers: bool,
    /// Monotonic counter allocating unique [`ClientBufferId`] values for live `wl_buffer` objects.
    next_client_buffer_id: u64,
    /// Live `wl_buffer` Wayland [`ObjectId`] to stable [`ClientBufferId`] registry.
    buffer_ids: HashMap<ObjectId, ClientBufferId>,
    /// Queue of [`ClientBufferId`]s whose backing `wl_buffer` was destroyed and must be evicted
    /// from GPU caches (`DmabufImportCache` / `ShmTextureCache`).
    evicted_client_buffers: Vec<ClientBufferId>,
    /// Terminal executable used by `Alt+Return` in interactive dev sessions.
    pub terminal_cmd: String,
}

impl KylverState {
    /// Initializes Smithay protocol globals and the pure [`kylver_core`] model.
    ///
    /// # Errors
    /// Returns an error if adding the XKB keyboard to the primary seat fails.
    pub fn new(
        display_handle: DisplayHandle,
        socket_name: String,
        initial_size: Size,
        track_renderer_buffers: bool,
        layouts_dir: Option<&Path>,
        workflows_dir: Option<&Path>,
        active_layout: Option<&str>,
    ) -> anyhow::Result<Self> {
        let layout_roots = LayoutPluginRegistry::default_roots(layouts_dir);
        let layout_registry = LayoutPluginRegistry::discover(layout_roots, active_layout);

        let workflow_roots = WorkflowRegistry::default_roots(workflows_dir);
        let workflow_registry = WorkflowRegistry::discover(workflow_roots);

        let mut watch_roots = layout_registry.roots().to_vec();
        watch_roots.extend(workflow_registry.roots().iter().cloned());
        let plugin_watcher = match PluginWatcher::new(watch_roots) {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                warn!(error = %err, "failed to initialize Luau plugin hot-reload watcher");
                None
            }
        };

        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, Vec::new());
        let dmabuf_state = DmabufState::new();
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&display_handle);
        let viewporter_state = ViewporterState::new::<Self>(&display_handle);
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&display_handle);
        let fractional_scale_state = FractionalScaleManagerState::new::<Self>(&display_handle);
        let xdg_activation_state = XdgActivationState::new::<Self>(&display_handle);
        let cursor_shape_state = CursorShapeManagerState::new::<Self>(&display_handle);
        let relative_pointer_state = RelativePointerManagerState::new::<Self>(&display_handle);
        let pointer_constraints_state = PointerConstraintsState::new::<Self>(&display_handle);
        let xwayland_shell_state = XWaylandShellState::new::<Self>(&display_handle);
        let xwayland_keyboard_grab_state = XWaylandKeyboardGrabState::new::<Self>(&display_handle);
        let _shell_manager_global =
            display_handle.create_global::<Self, KylverShellManagerV1, ()>(1, ());
        let _screencopy_global =
            display_handle.create_global::<Self, ZwlrScreencopyManagerV1, ()>(3, ());
        let popups = PopupManager::default();
        let theme_store = ThemeStore::load_default();
        let shell = ShellProtocolState::new();
        let capture = CaptureManager::new();

        let mut seat = seat_state.new_wl_seat(&display_handle, "seat-0");
        let keyboard = seat
            .add_keyboard(XkbConfig::default(), 200, 25)
            .map_err(|err| anyhow::anyhow!("failed to initialize xkb keyboard: {err}"))?;
        let pointer = seat.add_pointer();

        let output = Output::new(
            "kylver-0".to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Kylver".to_owned(),
                model: "Virtual".to_owned(),
            },
        );
        let mode = OutputMode {
            size: (initial_size.width.max(1), initial_size.height.max(1)).into(),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            None,
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        let _output_global = output.create_global::<Self>(&display_handle);

        let terminal_cmd =
            std::env::var("KYLVER_DEV_TERMINAL").unwrap_or_else(|_| "foot".to_owned());

        let mut core = CoreState::new(initial_size);
        let available_layouts = layout_registry.ordered_layout_ids();
        let default_layout = layout_registry.active_id().to_owned();
        let _ = kylver_core::reduce(
            &mut core,
            Action::SetAvailableLayouts {
                layouts: available_layouts,
                default_layout,
            },
        );

        let now = Instant::now();
        Ok(Self {
            core,
            reconciler: SpringReconciler::new(SpringConfig::default()),
            last_tick: now,
            last_plugin_poll: now,
            layout_registry,
            workflow_registry,
            plugin_watcher,
            theme_store,
            shell,
            capture,
            headless_mode: false,
            state_revision: 1,
            default_top_inset: 0,
            last_output_refresh_mhz: 60_000,
            modifiers: ModifiersState::default(),
            display_handle,
            socket_name,
            compositor_state,
            xdg_shell_state,
            xdg_decoration_state,
            shm_state,
            dmabuf_state,
            dmabuf_global: None,
            drm_syncobj_state: None,
            output_manager_state,
            seat_state,
            data_device_state,
            primary_selection_state,
            viewporter_state,
            single_pixel_buffer_state,
            fractional_scale_state,
            xdg_activation_state,
            cursor_shape_state,
            relative_pointer_state,
            pointer_constraints_state,
            xwayland_shell_state,
            xwayland_keyboard_grab_state,
            xwm: None,
            xwayland_display: None,
            xwayland_client: None,
            xwayland_loop_handle: None,
            popups,
            seat,
            keyboard,
            pointer,
            cursor_status: CursorImageStatus::default_named(),
            dnd_active: false,
            dnd_icon: None,
            output,
            windows: HashMap::new(),
            surface_to_window: HashMap::new(),
            x11_to_window: HashMap::new(),
            override_redirect_windows: Vec::new(),
            pointer_location: (0.0, 0.0).into(),
            start_time: now,
            should_quit: false,
            needs_redraw: true,
            pending_vt_switch: None,
            track_renderer_buffers,
            next_client_buffer_id: 1,
            buffer_ids: HashMap::new(),
            evicted_client_buffers: Vec::new(),
            terminal_cmd,
        })
    }

    /// Advertises `zwp_linux_dmabuf_v1` for GPU-accelerated Wayland clients, destroying any
    /// previously advertised global first so clients never see duplicate globals.
    pub fn init_dmabuf(
        &mut self,
        formats: impl IntoIterator<Item = Format>,
        default_feedback: Option<&DmabufFeedback>,
    ) {
        if let Some(prev) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, prev);
        }
        let global = if let Some(feedback) = default_feedback {
            self.dmabuf_state
                .create_global_with_default_feedback::<Self>(&self.display_handle, feedback)
        } else {
            self.dmabuf_state
                .create_global::<Self>(&self.display_handle, formats)
        };
        self.dmabuf_global = Some(global);
    }

    /// Advertises `zwp_linux_dmabuf_v1` directly from Vulkan-probed [`DrmFormatModifier`] pairs
    /// (`VulkanHostContext::drm_format_modifiers()`), optionally attaching a `SCANOUT` preference
    /// tranche from KMS primary-plane formats when `main_device_rdev` is available.
    ///
    /// Gracefully skips advertisement (and destroys any previously advertised global, e.g. on
    /// software fallback after `GPU_LOST`) and returns `false` when `modifiers` yields no
    /// sampleable formats.
    pub fn init_dmabuf_from_vulkan(
        &mut self,
        modifiers: &[DrmFormatModifier],
        scanout_formats: Option<&[ScanoutFormatModifier]>,
        main_device_rdev: Option<u64>,
    ) -> bool {
        let (formats, feedback) =
            build_vulkan_dmabuf_feedback(modifiers, scanout_formats, main_device_rdev);
        if formats.is_empty() {
            if let Some(prev) = self.dmabuf_global.take() {
                self.dmabuf_state
                    .destroy_global::<Self>(&self.display_handle, prev);
            }
            debug!("skipping zwp_linux_dmabuf_v1 advertisement: no sampleable Vulkan formats");
            return false;
        }
        info!(
            format_count = formats.len(),
            has_feedback = feedback.is_some(),
            has_scanout_hints = scanout_formats.is_some_and(|s| !s.is_empty()),
            "advertising Vulkan-driven zwp_linux_dmabuf_v1"
        );
        self.init_dmabuf(formats, feedback.as_ref());
        true
    }

    /// Returns `true` if `zwp_linux_dmabuf_v1` is currently advertised.
    #[must_use]
    pub const fn has_dmabuf(&self) -> bool {
        self.dmabuf_global.is_some()
    }

    /// Advertises `wp_linux_drm_syncobj_manager_v1` when both the Vulkan device supports explicit
    /// sync (`VulkanHostContext::supports_explicit_sync()`) and `drm_node_fd` supports kernel
    /// `syncobj_eventfd`.
    ///
    /// Gracefully skips advertisement on headless runs, software Vulkan (`llvmpipe`), or missing
    /// DRM node FDs without failing compositor startup.
    pub fn init_drm_syncobj(
        &mut self,
        drm_node_fd: Option<DrmDeviceFd>,
        supports_explicit_sync: bool,
    ) -> SyncobjInitStatus {
        let status = evaluate_syncobj_readiness(
            drm_node_fd.as_ref(),
            supports_explicit_sync,
            self.drm_syncobj_state.is_some(),
        );
        if status == SyncobjInitStatus::Advertised
            && let Some(fd) = drm_node_fd
        {
            self.drm_syncobj_state = Some(DrmSyncobjState::new::<Self>(&self.display_handle, fd));
            info!("advertised wp_linux_drm_syncobj_manager_v1 explicit sync global");
        } else {
            debug!(
                ?status,
                "skipping wp_linux_drm_syncobj_manager_v1 advertisement"
            );
        }
        status
    }

    /// Updates the DRM import device used by an active `wp_linux_drm_syncobj_manager_v1` global
    /// (for example after DRM session resume or GPU reset). Returns `true` if updated.
    pub fn update_drm_syncobj_device(&mut self, drm_node_fd: DrmDeviceFd) -> bool {
        if let Some(state) = self.drm_syncobj_state.as_mut() {
            state.update_device(drm_node_fd);
            true
        } else {
            false
        }
    }

    /// Returns `true` if `wp_linux_drm_syncobj_manager_v1` is currently advertised.
    #[must_use]
    pub const fn has_drm_syncobj(&self) -> bool {
        self.drm_syncobj_state.is_some()
    }

    /// Returns the stable, monotonically allocated [`ClientBufferId`] for a live `wl_buffer`,
    /// assigning a new ID if this buffer has not been tracked yet.
    ///
    /// Dead buffers (`!buffer.is_alive()`) are never inserted into the live tracking map so
    /// stale references can never leak entries after `buffer_destroyed` has already fired.
    pub fn client_buffer_id(&mut self, buffer: &wl_buffer::WlBuffer) -> ClientBufferId {
        let object_id = buffer.id();
        if let Some(&existing) = self.buffer_ids.get(&object_id) {
            return existing;
        }
        let assigned = ClientBufferId(self.next_client_buffer_id);
        self.next_client_buffer_id = self.next_client_buffer_id.wrapping_add(1).max(1);
        if buffer.is_alive() {
            self.buffer_ids.insert(object_id, assigned);
        }
        assigned
    }

    /// Pure read-only lookup for an already-tracked `wl_buffer`'s [`ClientBufferId`] (assigned
    /// eagerly on `wl_surface::commit` or via [`Self::client_buffer_id`]).
    #[must_use]
    pub fn lookup_client_buffer_id(&self, buffer: &wl_buffer::WlBuffer) -> Option<ClientBufferId> {
        self.buffer_ids.get(&buffer.id()).copied()
    }

    /// Drains and returns all [`ClientBufferId`]s whose backing `wl_buffer` objects were destroyed
    /// since the previous call, ready for `DmabufImportCache::evict` / `ShmTextureCache::evict`.
    pub fn take_evicted_client_buffers(&mut self) -> Vec<ClientBufferId> {
        std::mem::take(&mut self.evicted_client_buffers)
    }

    /// Returns the number of currently live tracked `wl_buffer` identities.
    #[must_use]
    pub fn tracked_client_buffer_count(&self) -> usize {
        self.buffer_ids.len()
    }

    /// Dispatches an [`Action`] through [`kylver_core::reduce_with_layout`] using the active Luau
    /// layout plugin and executes emitted [`Effect`]s.
    pub fn dispatch(&mut self, action: Action) {
        let should_broadcast = !matches!(
            action,
            Action::UpdateGrab { .. } | Action::WindowCommittedSize { .. }
        );
        let effects = kylver_core::reduce_with_layout(
            &mut self.core,
            action,
            Some(&mut self.layout_registry),
        );
        for effect in effects {
            self.execute_effect(effect);
        }
        // Keep visual state synchronized immediately for snapped live drags and newly opened windows.
        let _ = self.reconciler.reconcile(&self.core, 0.0);
        self.sync_x11_geometries();
        if should_broadcast {
            self.push_shell_state_snapshot();
        }
        self.needs_redraw = true;
    }

    /// Builds a structured [`CompositorSnapshot`] reflecting live workspaces, layouts, open
    /// windows, outputs, theme metadata, and mounted `kylver-shell` panels.
    #[must_use]
    pub fn compositor_snapshot(&self) -> CompositorSnapshot {
        let theme = self.theme_store.snapshot();
        let roundness_percent = (theme.tokens.roundness * 100.0).round().clamp(0.0, 200.0) as u16;
        let out_size = self.core.output_size();

        let workspaces = self
            .core
            .workspace_summaries(MIN_WORKSPACE_SLOTS)
            .into_iter()
            .map(|ws| WorkspaceSnapshot {
                id: ws.id,
                name: ws.id.to_string(),
                layout_id: self.core.workspace_layout_id(ws.id).to_owned(),
                window_count: ws.window_count,
                active: ws.active,
                urgent: false,
            })
            .collect();

        let outputs = vec![OutputSummary {
            name: self.output.name(),
            width: u32::try_from(out_size.width.max(1)).unwrap_or(1),
            height: u32::try_from(out_size.height.max(1)).unwrap_or(1),
            refresh_mhz: u32::try_from(self.last_output_refresh_mhz.max(0)).unwrap_or(60_000),
            scale_120: 120,
            focused: true,
        }];

        CompositorSnapshot {
            wayland_display: self.socket_name.clone(),
            active_workspace: self.core.active_workspace(),
            active_layout: self.core.active_layout_id().to_owned(),
            available_layouts: self.core.available_layouts().to_vec(),
            focused_window_id: self.core.focused_window().map(|id| id.0),
            shell_connected: self.shell.is_connected(),
            theme_name: theme.tokens.name.clone(),
            roundness_percent,
            workspaces,
            windows: self.window_summaries(),
            outputs,
            panels: self.shell.panel_summaries(),
            capture: self.capture.status_snapshot(),
        }
    }

    /// Returns structured summaries of all managed top-level windows across all workspaces.
    #[must_use]
    pub fn window_summaries(&self) -> Vec<WindowSummary> {
        let focused = self.core.focused_window();
        self.core
            .window_order()
            .iter()
            .filter_map(|&id| {
                let win_state = self.core.window(id)?;
                let (app_id, title) = self
                    .windows
                    .get(&id)
                    .map(managed_window_metadata)
                    .unwrap_or_default();
                let pose = self.visual_pose(id).unwrap_or(win_state.desired_pose);
                let geometry = [
                    pose.rect.x.round() as i32,
                    pose.rect.y.round() as i32,
                    (pose.rect.width.round() as i32).max(0),
                    (pose.rect.height.round() as i32).max(0),
                ];
                Some(WindowSummary {
                    id: id.0,
                    app_id,
                    title,
                    workspace_id: win_state.workspace,
                    focused: focused == Some(id),
                    floating: win_state.floating,
                    fullscreen: win_state.fullscreen,
                    geometry,
                })
            })
            .collect()
    }

    /// Pushes an updated JSON [`CompositorSnapshot`] over `kylver_shell_v1` if any trusted shell
    /// client is connected and the snapshot changed.
    pub fn push_shell_state_snapshot(&mut self) {
        self.state_revision = self.state_revision.wrapping_add(1);
        if !self.shell.is_connected() {
            return;
        }
        let snapshot = self.compositor_snapshot();
        if let Ok(json) = serde_json::to_string(&snapshot) {
            self.shell.broadcast_state_snapshot(json);
        }
    }

    /// Serializes the active [`kylver_tokens::SemanticTokens`] snapshot to TOML for
    /// `kylver_shell_manager_v1.theme_changed`.
    #[must_use]
    pub fn theme_toml_payload(&self) -> String {
        let snap = self.theme_store.snapshot();
        toml::to_string_pretty(&snap.tokens).unwrap_or_default()
    }

    /// Reloads layered system/user theme TOML files and broadcasts `theme_changed` +
    /// `state_snapshot` to any connected `kylver-shell`.
    pub fn reload_theme(&mut self) -> Arc<ThemeSnapshot> {
        let snap = self.theme_store.reload();
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        snap
    }

    /// Switches the active theme to a recognized bundled preset (e.g. `"nord"`, `"tokyo-night"`)
    /// and broadcasts `theme_changed` + `state_snapshot`.
    ///
    /// # Errors
    /// Returns an error string if `name` does not match any bundled theme preset.
    pub fn set_theme_preset(&mut self, name: &str) -> Result<Arc<ThemeSnapshot>, String> {
        let Some(preset) = preset_by_name(name) else {
            return Err(format!("unknown theme preset `{name}`"));
        };
        let snap = self.theme_store.replace(preset);
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        Ok(snap)
    }

    /// Updates the `0–200%` parametric roundness multiplier in memory and broadcasts
    /// `theme_changed` + `state_snapshot`.
    pub fn set_theme_roundness(&mut self, percent: u16) -> Arc<ThemeSnapshot> {
        let clamped_pct = percent.min(200);
        let roundness = f32::from(clamped_pct) / 100.0;
        let snap = self.theme_store.apply_override(&ThemeOverride {
            roundness: Some(roundness),
            ..ThemeOverride::default()
        });
        let payload = toml::to_string_pretty(&snap.tokens).unwrap_or_default();
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.needs_redraw = true;
        snap
    }

    /// Activates a named layout plugin on the active workspace (accepting either full plugin IDs
    /// such as `"kylver.dwindle"` or short suffixes like `"dwindle"`).
    ///
    /// # Errors
    /// Returns an error message if no registered layout plugin matches `requested`.
    pub fn set_layout(&mut self, requested: &str) -> Result<String, String> {
        let needle = requested.trim();
        let available = self.core.available_layouts().to_vec();
        let resolved = available
            .iter()
            .find(|id| id.eq_ignore_ascii_case(needle))
            .or_else(|| {
                let prefixed = format!("kylver.{needle}");
                available
                    .iter()
                    .find(|id| id.eq_ignore_ascii_case(&prefixed))
            })
            .cloned()
            .ok_or_else(|| format!("layout `{needle}` is not registered"))?;

        for _ in 0..available.len() {
            if self.core.active_layout_id() == resolved {
                break;
            }
            self.dispatch(Action::CycleWorkspaceLayout);
        }
        Ok(resolved)
    }

    /// Focuses window `id`, switching to its workspace first if needed. Returns `true` if the
    /// window exists.
    pub fn focus_window(&mut self, id: WindowId) -> bool {
        let Some(workspace) = self.core.window(id).map(|w| w.workspace) else {
            return false;
        };
        if workspace != self.core.active_workspace() {
            self.dispatch(Action::SwitchWorkspace(workspace));
        }
        self.dispatch(Action::FocusWindow { id });
        true
    }

    /// Sends a graceful close request to window `id`. Returns `true` if the window exists.
    pub fn close_window(&mut self, id: WindowId) -> bool {
        let Some(window) = self.windows.get(&id) else {
            return false;
        };
        match window {
            ManagedWindow::Wayland(toplevel) => toplevel.send_close(),
            ManagedWindow::X11(x11) => {
                let _ = x11.close();
            }
        }
        true
    }

    /// Removes a destroyed or disconnected shell panel and synchronizes exclusive zones, keyboard
    /// focus, and state snapshots.
    pub fn remove_shell_panel(&mut self, id: PanelId) {
        if self.shell.remove_panel(id).is_some() {
            self.sync_shell_exclusive_zone();
            self.sync_shell_keyboard_focus();
            let time_ms = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
            self.refresh_pointer_focus(time_ms);
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
    }

    /// Recomputes the compositor top inset from visible `kylver-shell` panels declaring a top
    /// exclusive zone (or restores [`Self::default_top_inset`] when no shell panels are mounted).
    pub fn sync_shell_exclusive_zone(&mut self) {
        let target_inset = if self.shell.has_mounted_panels() {
            self.shell.top_exclusive_inset()
        } else {
            self.default_top_inset
        };
        if self.core.top_inset() != target_inset {
            self.dispatch(Action::SetTopInset(target_inset));
        }
    }

    /// Synchronizes seat keyboard focus with visible `kylver-shell` panels requesting
    /// [`KeyboardInteractivity::Exclusive`], restoring managed window focus when none are visible.
    pub fn sync_shell_keyboard_focus(&mut self) {
        if let Some(exclusive_surface) = self.shell.exclusive_keyboard_surface() {
            let target = Some(FocusTarget::ShellPanel(exclusive_surface));
            if self.keyboard.current_focus() != target {
                self.deactivate_pointer_constraint();
                let keyboard = self.keyboard.clone();
                if keyboard.is_grabbed() {
                    keyboard.unset_grab(self);
                }
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.set_focus(self, target, serial);
            }
            return;
        }

        // If keyboard focus was on a shell panel that is now gone, hidden, or no longer interactive,
        // restore keyboard focus to the currently focused managed window.
        let should_restore = match self.keyboard.current_focus() {
            Some(FocusTarget::ShellPanel(ref surf)) => {
                self.shell.panel_for_surface(surf).is_none_or(|panel| {
                    !panel.visible
                        || panel.keyboard_interactivity != KeyboardInteractivity::OnDemand
                })
            }
            _ => false,
        };
        if should_restore {
            let target = self.focused_window_target();
            let keyboard = self.keyboard.clone();
            if keyboard.is_grabbed() && keyboard.current_focus() != target {
                keyboard.unset_grab(self);
            }
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.set_focus(self, target, serial);
        }
    }

    /// Immediately acknowledges any pending `commit_frame`s with `frame_done` when no GPU
    /// `MemfdPanelHost` is available (headless or fallback mode).
    pub fn ack_headless_shell_frames(&mut self) {
        for panel in self.shell.panels_mut() {
            if let Some(meta) = panel.pending_commit.take() {
                panel.last_frame_seq = Some(meta.frame_seq);
                if panel.resource.is_alive() {
                    panel.resource.frame_done(meta.slot_idx, meta.frame_seq);
                }
            }
        }
    }

    /// Hit-tests visible `kylver-shell` panels front-to-back (`Overlay` → `Top` → `Bar` →
    /// `Bottom` → `Background`) at the current logical pointer position.
    #[must_use]
    pub fn shell_panel_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        self.shell_panel_under_pointer_in_layers(0, 4)
    }

    fn shell_panel_under_pointer_in_layers(
        &self,
        min_rank: u8,
        max_rank: u8,
    ) -> Option<(FocusTarget, Point<f64, Logical>)> {
        let px = self.pointer_location.x;
        let py = self.pointer_location.y;
        let has_fullscreen = self.core.has_active_fullscreen();

        for panel in self.shell.visible_panels_front_to_back() {
            if panel.role == PanelRole::Hud {
                continue;
            }
            let rank = panel_layer_rank(panel.layer);
            if rank < min_rank || rank > max_rank {
                continue;
            }
            if has_fullscreen && panel.layer != PanelLayer::Overlay {
                continue;
            }
            if panel.geometry.contains(px, py) {
                let origin: Point<f64, Logical> =
                    (f64::from(panel.geometry.x), f64::from(panel.geometry.y)).into();
                return Some((FocusTarget::ShellPanel(panel.surface.clone()), origin));
            }
        }
        None
    }

    fn focused_window_target(&self) -> Option<FocusTarget> {
        self.core
            .focused_window()
            .and_then(|win_id| self.windows.get(&win_id))
            .and_then(|win| match win {
                ManagedWindow::Wayland(toplevel) => {
                    Some(FocusTarget::Wayland(toplevel.wl_surface().clone()))
                }
                ManagedWindow::X11(x11) => x11.wl_surface().map(|_| FocusTarget::X11(x11.clone())),
            })
    }

    /// Returns elapsed compositor uptime in milliseconds (clamped to `u32::MAX` for Wayland
    /// input timestamps).
    #[must_use]
    pub fn elapsed_ms(&self) -> u32 {
        u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX)
    }

    /// Consumes the pending redraw flag set by Wayland surface commits or reducer actions.
    #[must_use]
    pub fn take_needs_redraw(&mut self) -> bool {
        std::mem::replace(&mut self.needs_redraw, false)
    }

    /// Advances critically damped window springs by elapsed frame time. Returns `true` if any
    /// animation is still in progress.
    pub fn tick_animations(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        self.reconciler.reconcile(&self.core, dt)
    }

    /// Returns the reconciled visual [`WindowPose`] for `id`, falling back to its desired pose.
    #[must_use]
    pub fn visual_pose(&self, id: WindowId) -> Option<WindowPose> {
        self.reconciler
            .visual_pose(id)
            .or_else(|| self.core.window(id).map(|w| w.desired_pose))
    }

    fn window_at_visual(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        self.reconciler
            .window_at(px, py)
            .or_else(|| self.core.window_at(px, py))
    }

    /// Polls the filesystem watcher (throttled to ~4 Hz) and live-reloads `.luau` layout and
    /// workflow plugins when edited on disk.
    pub fn poll_plugin_reloads(&mut self) {
        let now = Instant::now();
        if now.saturating_duration_since(self.last_plugin_poll)
            < std::time::Duration::from_millis(250)
        {
            return;
        }
        self.last_plugin_poll = now;

        let changed = self
            .plugin_watcher
            .as_ref()
            .is_some_and(PluginWatcher::poll_changed);
        if changed {
            info!(
                active_layout = %self.layout_registry.active_id(),
                "detected Luau plugin change; reloading layouts and workflows"
            );
            self.layout_registry.rescan_and_reload();
            self.workflow_registry.rescan_and_reload();
            let available_layouts = self.layout_registry.ordered_layout_ids();
            let default_layout = self.layout_registry.active_id().to_owned();
            self.dispatch(Action::SetAvailableLayouts {
                layouts: available_layouts,
                default_layout,
            });
            self.dispatch(Action::Relayout);
        }
    }

    /// Evaluates `chord` against the active `.luau` workflow plugins and dispatches any emitted
    /// [`Action`]s through the pure Elm reducer. Returns `true` if the chord was intercepted.
    pub fn trigger_key_chord(&mut self, chord: &KeyChord) -> bool {
        let ctx = self.workflow_context();
        let Some(actions) = self.workflow_registry.dispatch_key(chord, &ctx) else {
            return false;
        };
        for action in actions {
            self.dispatch(action);
        }
        true
    }

    fn workflow_context(&self) -> WorkflowContext {
        let focused_id = self.core.focused_window();
        let focused_floating = focused_id
            .and_then(|id| self.core.window(id))
            .is_some_and(|w| w.floating);
        WorkflowContext {
            terminal: self.terminal_cmd.clone(),
            focused_id,
            window_count: self.core.window_order().len(),
            master_ratio: self.core.master_ratio(),
            focused_floating,
        }
    }

    fn is_mod_held(&self) -> bool {
        self.modifiers.alt || self.modifiers.logo
    }

    fn execute_effect(&mut self, effect: Effect) {
        match effect {
            Effect::ConfigureWindow {
                id,
                size,
                activated,
                tiled,
                fullscreen,
            } => {
                if let Some(window) = self.windows.get(&id) {
                    match window {
                        ManagedWindow::Wayland(toplevel) => {
                            toplevel.with_pending_state(|pending| {
                                pending.size = Some((size.width.max(1), size.height.max(1)).into());
                                if activated {
                                    pending.states.set(xdg_toplevel::State::Activated);
                                } else {
                                    pending.states.unset(xdg_toplevel::State::Activated);
                                }
                                if fullscreen {
                                    pending.states.set(xdg_toplevel::State::Fullscreen);
                                } else {
                                    pending.states.unset(xdg_toplevel::State::Fullscreen);
                                }
                                for edge in [
                                    xdg_toplevel::State::TiledLeft,
                                    xdg_toplevel::State::TiledRight,
                                    xdg_toplevel::State::TiledTop,
                                    xdg_toplevel::State::TiledBottom,
                                ] {
                                    if tiled {
                                        pending.states.set(edge);
                                    } else {
                                        pending.states.unset(edge);
                                    }
                                }
                            });
                            toplevel.send_configure();
                        }
                        ManagedWindow::X11(x11) => {
                            let _ = x11.set_fullscreen(fullscreen);
                            let _ = x11.set_activated(activated);
                        }
                    }
                }
            }
            Effect::SetKeyboardFocus { id } => {
                if let Some(win_id) = id
                    && let Some(ManagedWindow::X11(x11)) = self.windows.get(&win_id).cloned()
                    && let Some(xwm) = self.xwm.as_mut()
                {
                    let _ = xwm.raise_window(&x11);
                }
                if self.shell.exclusive_keyboard_surface().is_some() {
                    self.sync_shell_keyboard_focus();
                    return;
                }
                let target = id
                    .and_then(|win_id| self.windows.get(&win_id))
                    .and_then(|win| match win {
                        ManagedWindow::Wayland(toplevel) => {
                            Some(FocusTarget::Wayland(toplevel.wl_surface().clone()))
                        }
                        ManagedWindow::X11(x11) => {
                            // Wait for `surface_associated` if the X11 surface has no `wl_surface`
                            // yet so `X11Surface::enter` fires both X11 SetInputFocus and Wayland
                            // `wl_keyboard::enter` together.
                            x11.wl_surface().map(|_| FocusTarget::X11(x11.clone()))
                        }
                    });
                let keyboard = self.keyboard.clone();
                if keyboard.is_grabbed() && keyboard.current_focus() != target {
                    keyboard.unset_grab(self);
                }
                if self.pointer.current_focus() != target {
                    self.deactivate_pointer_constraint();
                }
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.set_focus(self, target, serial);
            }
            Effect::CloseWindow { id } => {
                if let Some(window) = self.windows.get(&id) {
                    match window {
                        ManagedWindow::Wayland(toplevel) => toplevel.send_close(),
                        ManagedWindow::X11(x11) => {
                            let _ = x11.close();
                        }
                    }
                }
            }
            Effect::SpawnProcess { program, args } => {
                info!(
                    cmd = %program,
                    ?args,
                    wayland_display = %self.socket_name,
                    xwayland_display = ?self.xwayland_display,
                    "executing SpawnProcess effect"
                );
                let mut cmd = Command::new(&program);
                cmd.args(&args)
                    .env("WAYLAND_DISPLAY", &self.socket_name)
                    .env("XDG_SESSION_TYPE", "wayland")
                    .env_remove("WAYLAND_SOCKET");
                if let Some(ref xdisp) = self.xwayland_display {
                    cmd.env("DISPLAY", xdisp);
                } else {
                    cmd.env_remove("DISPLAY");
                }
                if let Err(err) = cmd.spawn() {
                    warn!(cmd = %program, error = %err, "failed to spawn process");
                }
            }
            Effect::QuitCompositor => {
                info!("executing QuitCompositor effect");
                self.should_quit = true;
            }
            Effect::ToggleLauncher => {
                if self.shell.is_connected() {
                    self.shell.send_launcher_command("toggle", "");
                } else {
                    debug!("ignoring ToggleLauncher effect while kylver-shell is not connected");
                }
            }
            Effect::OpenCaptureOverlay { mode } => {
                let parsed = match mode.as_deref() {
                    Some("video") => CaptureOverlayMode::Video,
                    _ => CaptureOverlayMode::Screenshot,
                };
                let _ = self.execute_capture_action(CaptureAction::Overlay { mode: Some(parsed) });
            }
            Effect::ToggleScreenRecording => {
                let _ = self.execute_capture_action(CaptureAction::RecordToggle {
                    target: CaptureTarget::FullScreen,
                    include_cursor: true,
                    audio: CaptureAudioMode::None,
                    fps: 60,
                });
            }
        }
    }

    /// Executes a [`CaptureAction`] through [`Self::capture`], emitting any `capture_command` /
    /// `capture_event` updates and pushing a fresh [`CompositorSnapshot`] to `kylver-shell`.
    ///
    /// # Errors
    /// Returns a human-readable error string if the capture request is invalid or fails.
    pub fn execute_capture_action(&mut self, action: CaptureAction) -> Result<String, String> {
        let output_size = self.core.output_size();
        let windows = self.window_summaries();
        let socket = self.socket_name.clone();
        let headless = self.headless_mode;
        match self
            .capture
            .handle_action(action, output_size, &windows, &socket, headless)
        {
            Ok(CaptureActionOutcome::OpenOverlay { mode }) => {
                if self.shell.is_connected() {
                    let args_json = serde_json::json!({ "mode": mode.as_str() }).to_string();
                    self.shell.send_capture_command("overlay", &args_json);
                    Ok(format!("Capture overlay opened ({})", mode.as_str()))
                } else {
                    Err("kylver-shell is not connected".to_owned())
                }
            }
            Ok(CaptureActionOutcome::Ok { message, event }) => {
                if let Some(ev) = event {
                    self.shell.send_capture_event(&ev);
                }
                self.push_shell_state_snapshot();
                self.needs_redraw = true;
                Ok(message)
            }
            Err(err) => {
                self.shell.send_capture_event(&CaptureEventPayload::Error {
                    message: err.clone(),
                });
                Err(err)
            }
        }
    }

    /// Decodes and executes a `kylver_shell_manager_v1.capture_request(action, args_json)` wire
    /// message from `kylver-shell`.
    pub fn execute_capture_wire_request(&mut self, action: &str, args_json: &str) {
        let parsed = if let Ok(act) = serde_json::from_str::<CaptureAction>(args_json) {
            Ok(act)
        } else {
            let args_val = serde_json::from_str::<serde_json::Value>(args_json)
                .unwrap_or(serde_json::Value::Null);
            let mut obj = match args_val {
                serde_json::Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            obj.entry("op".to_owned())
                .or_insert_with(|| serde_json::Value::String(action.to_owned()));
            serde_json::from_value::<CaptureAction>(serde_json::Value::Object(obj))
                .map_err(|err| format!("invalid capture_request({action}): {err}"))
        };

        match parsed {
            Ok(capture_action) => {
                if let Err(err) = self.execute_capture_action(capture_action) {
                    warn!(action = %action, error = %err, "shell capture_request failed");
                }
            }
            Err(err) => {
                warn!(action = %action, error = %err, "failed to parse shell capture_request");
                self.shell
                    .send_capture_event(&CaptureEventPayload::Error { message: err });
            }
        }
    }

    /// Drains completed async screenshot/recording events, emits `capture_event`, and refreshes
    /// the compositor state snapshot if anything changed.
    pub fn poll_capture_completions(&mut self) -> bool {
        let events = self.capture.poll_completions();
        if events.is_empty() {
            return false;
        }
        for ev in &events {
            self.shell.send_capture_event(ev);
        }
        self.push_shell_state_snapshot();
        true
    }

    /// Runs any pending GPU captures (screenshots, `zwlr_screencopy`, or due recording frames)
    /// without borrow conflicts against `KylverState`.
    pub fn process_gpu_captures(
        &mut self,
        renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
        scene: &mut SceneRenderState,
        cursor_buffer: Option<&smithay::backend::renderer::element::memory::MemoryRenderBuffer>,
    ) {
        if !self.capture.has_work_due() {
            return;
        }
        let mut capture = std::mem::take(&mut self.capture);
        capture.process_gpu_captures(renderer, self, scene, cursor_buffer);
        self.capture = capture;
    }

    /// Updates output geometry and runs [`Action::OutputResized`].
    pub fn resize_output(&mut self, size: Size) {
        self.resize_output_with_refresh(size, 60_000);
    }

    /// Updates output geometry with an explicit refresh rate in millihertz (e.g. `120_000` for
    /// 120 Hz) and runs [`Action::OutputResized`].
    pub fn resize_output_with_refresh(&mut self, size: Size, refresh_mhz: i32) {
        let clamped = Size::new(size.width.max(1), size.height.max(1));
        let refresh = refresh_mhz.max(1_000);
        self.last_output_refresh_mhz = refresh;
        let mode = OutputMode {
            size: (clamped.width, clamped.height).into(),
            refresh,
        };
        self.output
            .change_current_state(Some(mode), None, None, None);
        self.output.set_preferred(mode);
        self.shell.configure_all_panels(
            u32::try_from(clamped.width).unwrap_or(1),
            u32::try_from(clamped.height).unwrap_or(1),
            120,
            &self.output.name(),
        );
        self.dispatch(Action::OutputResized(clamped));
    }

    /// Consumes a pending virtual terminal switch target (`1..=12`) triggered via `Ctrl+Alt+F1..F12`.
    #[must_use]
    pub fn take_pending_vt_switch(&mut self) -> Option<i32> {
        self.pending_vt_switch.take()
    }

    /// Clamps a logical pointer position to the current primary output bounds.
    #[must_use]
    pub fn clamp_pointer(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        let out_size = self.core.output_size();
        let max_x = f64::from((out_size.width - 1).max(0));
        let max_y = f64::from((out_size.height - 1).max(0));
        (pos.x.clamp(0.0, max_x), pos.y.clamp(0.0, max_y)).into()
    }

    /// Returns `true` while the focused surface holds an active `zwp_locked_pointer_v1` lock.
    #[must_use]
    pub fn is_pointer_locked(&self) -> bool {
        let Some(focus) = self.pointer.current_focus() else {
            return false;
        };
        let Some(wl) = focus.wl_surface() else {
            return false;
        };
        with_pointer_constraint(&wl, &self.pointer, |constraint| {
            matches!(
                constraint.as_deref(),
                Some(PointerConstraint::Locked(_)) if constraint.as_ref().is_some_and(|c| c.is_active())
            )
        })
    }

    /// Returns `true` while the focused surface holds an active pointer lock or confinement.
    #[must_use]
    pub fn has_active_pointer_constraint(&self) -> bool {
        let Some(focus) = self.pointer.current_focus() else {
            return false;
        };
        let Some(wl) = focus.wl_surface() else {
            return false;
        };
        with_pointer_constraint(&wl, &self.pointer, |constraint| {
            constraint.is_some_and(|c| c.is_active())
        })
    }

    /// Deactivates any active pointer lock/confinement on the current pointer focus (e.g. when
    /// opening the Start Menu or switching workspaces/windows).
    pub fn deactivate_pointer_constraint(&mut self) {
        let Some(focus) = self.pointer.current_focus() else {
            return;
        };
        let Some(wl) = focus.wl_surface() else {
            return;
        };
        with_pointer_constraint(&wl, &self.pointer, |constraint| {
            if let Some(c) = constraint
                && c.is_active()
            {
                c.deactivate();
            }
        });
    }

    fn surface_bounds_for_wl(&self, surface: &WlSurface) -> Option<Rectangle<f64, Logical>> {
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && let Some(win) = self.core.window(win_id)
        {
            let pose = self.visual_pose(win_id).unwrap_or(win.desired_pose);
            let vis_w = f64::from((pose.rect.width * pose.scale).max(1.0));
            let vis_h = f64::from((pose.rect.height * pose.scale).max(1.0));
            let vis_x = f64::from(pose.rect.x)
                + (f64::from(pose.rect.width) - vis_w) * f64::from(pose.anchor.x);
            let vis_y = f64::from(pose.rect.y)
                + (f64::from(pose.rect.height) - vis_h) * f64::from(pose.anchor.y);
            let geo_offset = if self
                .windows
                .get(&win_id)
                .and_then(ManagedWindow::as_wayland)
                .is_some()
            {
                window_geometry_offset(surface)
            } else {
                (0, 0).into()
            };
            return Some(Rectangle::new(
                (
                    f64::from(vis_x.round() as i32 - geo_offset.x),
                    f64::from(vis_y.round() as i32 - geo_offset.y),
                )
                    .into(),
                (vis_w, vis_h).into(),
            ));
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
        {
            let geo = or_win.geometry();
            return Some(Rectangle::new(
                (f64::from(geo.loc.x), f64::from(geo.loc.y)).into(),
                (f64::from(geo.size.w.max(1)), f64::from(geo.size.h.max(1))).into(),
            ));
        }
        if let Some(panel) = self.shell.panel_for_surface(surface) {
            return Some(Rectangle::new(
                (f64::from(panel.geometry.x), f64::from(panel.geometry.y)).into(),
                (
                    f64::from(panel.geometry.width.max(1)),
                    f64::from(panel.geometry.height.max(1)),
                )
                    .into(),
            ));
        }
        None
    }

    fn try_activate_pointer_constraint(&self, target: &FocusTarget, origin: Point<f64, Logical>) {
        let Some(wl) = target.wl_surface() else {
            return;
        };
        let local = self.pointer_location - origin;
        with_pointer_constraint(&wl, &self.pointer, |constraint| {
            if let Some(c) = constraint
                && !c.is_active()
                && c.region()
                    .is_none_or(|region| region.contains(local.to_i32_round()))
            {
                c.activate();
            }
        });
    }

    /// Processes a relative pointer device motion event (`libinput` / hardware mouse) with full
    /// `zwp_relative_pointer_v1` and `zwp_pointer_constraints_v1` (locked / confined) support.
    ///
    /// Returns `true` if the visible cursor position moved on screen.
    pub fn apply_relative_pointer_motion(
        &mut self,
        delta: Point<f64, Logical>,
        delta_unaccel: Point<f64, Logical>,
        time_msec: u32,
        utime: u64,
    ) -> bool {
        if self.core.active_grab().is_some() {
            let next = self.clamp_pointer(self.pointer_location + delta);
            self.pointer_location = next;
            self.dispatch(Action::UpdateGrab {
                pointer: (next.x as f32, next.y as f32),
            });
            return true;
        }

        let serial = SERIAL_COUNTER.next_serial();
        let rel_event = RelativeMotionEvent {
            delta,
            delta_unaccel,
            utime,
        };

        // Check active lock/confinement on the currently focused pointer target first so FPS
        // camera turning never hits screen edges or escapes into the top bar.
        if let Some(focus) = self.pointer.current_focus()
            && let Some(wl) = focus.wl_surface().map(std::borrow::Cow::into_owned)
        {
            enum ActiveConstraint {
                Locked,
                Confined(Option<smithay::wayland::compositor::RegionAttributes>),
                None,
            }

            let active = with_pointer_constraint(&wl, &self.pointer, |constraint| match constraint
                .as_deref()
            {
                Some(PointerConstraint::Locked(_))
                    if constraint.as_ref().is_some_and(|c| c.is_active()) =>
                {
                    ActiveConstraint::Locked
                }
                Some(PointerConstraint::Confined(confined))
                    if constraint.as_ref().is_some_and(|c| c.is_active()) =>
                {
                    ActiveConstraint::Confined(confined.region().cloned())
                }
                _ => ActiveConstraint::None,
            });

            match active {
                ActiveConstraint::Locked => {
                    let origin = self
                        .surface_bounds_for_wl(&wl)
                        .map(|r| r.loc)
                        .unwrap_or_default();
                    let pointer = self.pointer.clone();
                    pointer.relative_motion(self, Some((focus, origin)), &rel_event);
                    pointer.frame(self);
                    return false;
                }
                ActiveConstraint::Confined(region) => {
                    if let Some(bounds) = self.surface_bounds_for_wl(&wl) {
                        let min_x = bounds.loc.x;
                        let min_y = bounds.loc.y;
                        let max_x = (bounds.loc.x + bounds.size.w - 1.0).max(min_x);
                        let max_y = (bounds.loc.y + bounds.size.h - 1.0).max(min_y);
                        let clamp_to_bounds = |p: Point<f64, Logical>| -> Point<f64, Logical> {
                            self.clamp_pointer(
                                (p.x.clamp(min_x, max_x), p.y.clamp(min_y, max_y)).into(),
                            )
                        };
                        let in_region = |p: Point<f64, Logical>| -> bool {
                            region.as_ref().is_none_or(|r| {
                                let local = p - bounds.loc;
                                r.contains(local.to_i32_round())
                            })
                        };

                        let cand_xy = clamp_to_bounds(self.pointer_location + delta);
                        let cand_x = clamp_to_bounds(
                            (self.pointer_location.x + delta.x, self.pointer_location.y).into(),
                        );
                        let cand_y = clamp_to_bounds(
                            (self.pointer_location.x, self.pointer_location.y + delta.y).into(),
                        );
                        let next = if in_region(cand_xy) {
                            cand_xy
                        } else if in_region(cand_x) {
                            cand_x
                        } else if in_region(cand_y) {
                            cand_y
                        } else {
                            self.pointer_location
                        };
                        self.pointer_location = next;
                        let pointer = self.pointer.clone();
                        pointer.motion(
                            self,
                            Some((focus.clone(), bounds.loc)),
                            &MotionEvent {
                                location: next,
                                serial,
                                time: time_msec,
                            },
                        );
                        pointer.relative_motion(self, Some((focus, bounds.loc)), &rel_event);
                        pointer.frame(self);
                        return true;
                    }
                }
                ActiveConstraint::None => {}
            }
        }

        // Unconstrained motion: move pointer, deliver both normal + relative motion, and activate
        // any pending pointer constraint on the surface under the cursor.
        let next = self.clamp_pointer(self.pointer_location + delta);
        self.pointer_location = next;
        let under = self.surface_under_pointer();
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            under.clone(),
            &MotionEvent {
                location: next,
                serial,
                time: time_msec,
            },
        );
        pointer.relative_motion(self, under.clone(), &rel_event);
        pointer.frame(self);

        if let Some((ref target, origin)) = under {
            self.try_activate_pointer_constraint(target, origin);
        }
        true
    }

    /// Applies a clamped pointer position to either an active grab or Wayland client pointer focus.
    pub fn apply_pointer_motion(&mut self, pos: Point<f64, Logical>, time_msec: u32) {
        let prev = self.pointer_location;
        let pos = self.clamp_pointer(pos);
        let delta = pos - prev;

        if self.core.active_grab().is_some() {
            self.pointer_location = pos;
            self.dispatch(Action::UpdateGrab {
                pointer: (pos.x as f32, pos.y as f32),
            });
            return;
        }

        if self.is_pointer_locked() {
            let utime = u64::from(time_msec) * 1_000;
            let _ = self.apply_relative_pointer_motion(delta, delta, time_msec, utime);
            return;
        }

        self.pointer_location = pos;
        let serial = SERIAL_COUNTER.next_serial();
        let under = self.surface_under_pointer();
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            under.clone(),
            &MotionEvent {
                location: pos,
                serial,
                time: time_msec,
            },
        );
        if delta.x != 0.0 || delta.y != 0.0 {
            pointer.relative_motion(
                self,
                under.clone(),
                &RelativeMotionEvent {
                    delta,
                    delta_unaccel: delta,
                    utime: u64::from(time_msec) * 1_000,
                },
            );
        }
        pointer.frame(self);
        if let Some((ref target, origin)) = under {
            self.try_activate_pointer_constraint(target, origin);
        }
    }

    /// Sends Wayland frame-done callbacks to every mapped toplevel, X11 surface, override-redirect
    /// window, and active popup surface tree.
    pub fn send_frame_callbacks(&self) {
        let time_ms = u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
        for window in self.windows.values() {
            if let Some(wl) = window.wl_surface() {
                send_frames_surface_tree(&wl, time_ms);
                if window.as_wayland().is_some() {
                    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                        send_frames_surface_tree(popup.wl_surface(), time_ms);
                    }
                }
            }
        }
        for or_win in &self.override_redirect_windows {
            if let Some(wl) = or_win.wl_surface() {
                send_frames_surface_tree(&wl, time_ms);
            }
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status {
            send_frames_surface_tree(cursor_surface, time_ms);
        }
        if let Some(ref dnd_icon) = self.dnd_icon {
            send_frames_surface_tree(&dnd_icon.surface, time_ms);
        }
    }

    /// Returns whether the Wayland seat pointer currently holds an active grab (e.g. a Chromium
    /// `xdg_popup` context menu grab).
    #[must_use]
    pub fn has_popup_grab(&self) -> bool {
        self.pointer.is_grabbed()
    }

    /// Refreshes pointer focus (or active `DnDGrab` target surface) at the current pointer
    /// coordinates without moving the cursor (used after DnD drops and cross-workspace drags).
    pub fn refresh_pointer_focus(&mut self, time_msec: u32) {
        let serial = SERIAL_COUNTER.next_serial();
        let under = self.surface_under_pointer();
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: self.pointer_location,
                serial,
                time: time_msec,
            },
        );
        pointer.frame(self);
    }

    /// Cancels an active client-initiated drag-and-drop session (e.g. when pressing `Escape`),
    /// sending `wl_data_source::cancelled` and restoring pointer focus cleanly.
    pub fn cancel_dnd(&mut self, serial: Serial, time_msec: u32) {
        if !self.dnd_active {
            return;
        }
        let pointer = self.pointer.clone();
        // Clear the DnD hover focus first so `DnDGrab::unset` treats the release as cancelled
        // rather than a validated drop on the surface under the cursor.
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location: self.pointer_location,
                serial,
                time: time_msec,
            },
        );
        pointer.unset_grab(self, serial, time_msec);
        pointer.frame(self);
        self.dnd_active = false;
        self.dnd_icon = None;
        self.refresh_pointer_focus(time_msec);
        self.needs_redraw = true;
    }

    /// Handles a pointer button press/release (shared between live backends and headless tests).
    pub fn apply_pointer_button(&mut self, button: u32, state: ButtonState, time_msec: u32) {
        const BTN_LEFT: u32 = 0x110;
        const BTN_RIGHT: u32 = 0x111;

        let serial = SERIAL_COUNTER.next_serial();
        let px = self.pointer_location.x as f32;
        let py = self.pointer_location.y as f32;

        if state == ButtonState::Released && self.core.active_grab().is_some() {
            self.dispatch(Action::EndGrab);
            return;
        }

        // When an xdg_popup or DnD grab is active, deliver button events directly to Smithay's
        // grab without starting window move/resize grabs or stealing focus mid-drag.
        if !self.pointer.is_grabbed() {
            if let Some((FocusTarget::ShellPanel(panel_surface), _)) = self.surface_under_pointer()
            {
                if state == ButtonState::Pressed
                    && self.shell.exclusive_keyboard_surface().is_none()
                    && self
                        .shell
                        .panel_for_surface(&panel_surface)
                        .is_some_and(|p| {
                            p.keyboard_interactivity == KeyboardInteractivity::OnDemand
                        })
                {
                    let keyboard = self.keyboard.clone();
                    keyboard.set_focus(self, Some(FocusTarget::ShellPanel(panel_surface)), serial);
                }
            } else {
                if state == ButtonState::Pressed
                    && self.is_mod_held()
                    && (button == BTN_LEFT || button == BTN_RIGHT)
                    && let Some((win_id, _, _)) = self.window_at_visual(px, py)
                {
                    if button == BTN_LEFT {
                        self.dispatch(Action::BeginMove {
                            window: win_id,
                            pointer: (px, py),
                        });
                    } else {
                        self.dispatch(Action::BeginResize {
                            window: win_id,
                            pointer: (px, py),
                        });
                    }
                    return;
                }

                if state == ButtonState::Pressed
                    && self.popup_surface_under_pointer().is_none()
                    && let Some((win_id, _, _)) = self.window_at_visual(px, py)
                {
                    self.dispatch(Action::FocusWindow { id: win_id });
                    // Clicking a managed window while an OnDemand shell panel held keyboard focus
                    // or an X11 window drifted out of focus restores keyboard focus cleanly.
                    let expected = self.focused_window_target();
                    if self.shell.exclusive_keyboard_surface().is_none()
                        && self.keyboard.current_focus() != expected
                    {
                        let keyboard = self.keyboard.clone();
                        keyboard.set_focus(self, expected, serial);
                    }
                }
            }
        }

        let was_dnd = self.dnd_active;
        let pointer = self.pointer.clone();
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial,
                time: time_msec,
            },
        );
        pointer.frame(self);

        // Immediately snap normal pointer focus onto the drop target after a DnD release so hover
        // and subsequent clicks work without requiring extra mouse movement.
        if was_dnd && !self.dnd_active {
            self.refresh_pointer_focus(time_msec);
        }
    }

    /// Processes a backend input event (keyboard shortcuts, pointer focus, and forwarding).
    pub fn handle_input_event<B: InputBackend>(&mut self, event: InputEvent<B>) {
        match event {
            InputEvent::Keyboard { event } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);
                let key_state = event.state();
                let keyboard = self.keyboard.clone();
                let mut cancel_dnd = false;

                let intercepted_actions = keyboard.input::<Vec<Action>, _>(
                    self,
                    event.key_code(),
                    key_state,
                    serial,
                    time,
                    |state, modifiers, keysym_handle| {
                        state.modifiers = *modifiers;
                        if key_state == KeyState::Pressed {
                            if let Some(vt) = vt_switch_target(keysym_handle.modified_sym().raw()) {
                                state.pending_vt_switch = Some(vt);
                                return FilterResult::Intercept(Vec::new());
                            }
                            let sym = keysym_handle
                                .raw_syms()
                                .first()
                                .copied()
                                .unwrap_or_else(|| keysym_handle.modified_sym());
                            if state.dnd_active && sym.raw() == xkb::keysyms::KEY_Escape {
                                cancel_dnd = true;
                                return FilterResult::Intercept(Vec::new());
                            }
                            let key_name = xkb::keysym_get_name(sym);
                            if !key_name.is_empty() {
                                // Keep `Super` (`Logo`) active everywhere, but stop stealing `Alt`
                                // chords while a fullscreen app/game is active so in-game `Alt+*`
                                // hotkeys pass through cleanly.
                                let allow_alt_mod = !state.core.has_active_fullscreen();
                                let chord = KeyChord::new(
                                    KeyModifiers {
                                        mod_key: modifiers.logo || (allow_alt_mod && modifiers.alt),
                                        shift: modifiers.shift,
                                        ctrl: modifiers.ctrl,
                                    },
                                    key_name,
                                );
                                let ctx = state.workflow_context();
                                if let Some(actions) =
                                    state.workflow_registry.dispatch_key(&chord, &ctx)
                                {
                                    return FilterResult::Intercept(actions);
                                }
                            }
                        }
                        FilterResult::Forward
                    },
                );

                if cancel_dnd {
                    self.cancel_dnd(serial, time);
                } else if let Some(actions) = intercepted_actions {
                    for action in actions {
                        self.dispatch(action);
                    }
                    // If the user switched workspaces mid-drag (e.g. `Mod+2` while dragging a
                    // file), immediately deliver `wl_data_device::enter` to the newly visible
                    // window under the pointer.
                    if self.dnd_active {
                        self.refresh_pointer_focus(time);
                    }
                }
            }
            InputEvent::PointerMotion { event } => {
                let _ = self.apply_relative_pointer_motion(
                    event.delta(),
                    event.delta_unaccel(),
                    event.time_msec(),
                    event.time(),
                );
            }
            InputEvent::PointerMotionAbsolute { event } => {
                let out_size = self.core.output_size();
                let pos = event.position_transformed((out_size.width, out_size.height).into());
                self.apply_pointer_motion(pos, event.time_msec());
            }
            InputEvent::PointerButton { event } => {
                self.apply_pointer_button(event.button_code(), event.state(), event.time_msec());
            }
            InputEvent::PointerAxis { event } => {
                let source = event.source();
                let horizontal = event
                    .amount(Axis::Horizontal)
                    .or_else(|| {
                        event
                            .amount_v120(Axis::Horizontal)
                            .map(|v| v * 15.0 / 120.0)
                    })
                    .unwrap_or(0.0);
                let vertical = event
                    .amount(Axis::Vertical)
                    .or_else(|| event.amount_v120(Axis::Vertical).map(|v| v * 15.0 / 120.0))
                    .unwrap_or(0.0);

                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                if horizontal != 0.0 {
                    frame = frame.value(Axis::Horizontal, horizontal);
                }
                if vertical != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical);
                }
                if source == AxisSource::Finger {
                    if event.amount(Axis::Horizontal) == Some(0.0) {
                        frame = frame.stop(Axis::Horizontal);
                    }
                    if event.amount(Axis::Vertical) == Some(0.0) {
                        frame = frame.stop(Axis::Vertical);
                    }
                }

                let pointer = self.pointer.clone();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }

    fn surface_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        // 1. Topmost Overlay & Top shell panels intercept pointer input above popups & windows
        //    (Top is skipped while a fullscreen window covers the output).
        if let Some(hit) = self.shell_panel_under_pointer_in_layers(
            panel_layer_rank(PanelLayer::Top),
            panel_layer_rank(PanelLayer::Overlay),
        ) {
            return Some(hit);
        }

        // 2. Popups and X11 override-redirect menus sit above regular windows and the bar.
        if let Some(hit) = self.popup_surface_under_pointer() {
            return Some(hit);
        }

        // 3. Docked Bar layer panels sit above managed windows (unless fullscreen).
        if let Some(hit) = self.shell_panel_under_pointer_in_layers(
            panel_layer_rank(PanelLayer::Bar),
            panel_layer_rank(PanelLayer::Bar),
        ) {
            return Some(hit);
        }

        let px = self.pointer_location.x;
        let py = self.pointer_location.y;

        // Check visible windows front-to-back using Smithay's `under_from_surface_tree` so
        // Chromium subsurfaces (video overlays, GPU canvases, tab strips) receive exact hits.
        let mut ordered: Vec<(WindowId, WindowPose)> = self
            .core
            .windows_back_to_front()
            .into_iter()
            .map(|w| (w.id, self.visual_pose(w.id).unwrap_or(w.desired_pose)))
            .collect();
        ordered.sort_by_key(|(id, pose)| (pose.z_index, *id));
        ordered.reverse();

        for (win_id, pose) in ordered {
            let vis_w = (pose.rect.width * pose.scale).max(1.0);
            let vis_h = (pose.rect.height * pose.scale).max(1.0);
            let vis_x = pose.rect.x + (pose.rect.width - vis_w) * pose.anchor.x;
            let vis_y = pose.rect.y + (pose.rect.height - vis_h) * pose.anchor.y;
            if px < f64::from(vis_x)
                || py < f64::from(vis_y)
                || px >= f64::from(vis_x + vis_w)
                || py >= f64::from(vis_y + vis_h)
            {
                continue;
            }
            let Some(window) = self.windows.get(&win_id) else {
                continue;
            };
            let Some(wl_surface) = window.wl_surface() else {
                continue;
            };
            let geo_offset = if window.as_wayland().is_some() {
                window_geometry_offset(&wl_surface)
            } else {
                (0, 0).into()
            };
            let surface_origin: Point<f64, Logical> = (
                f64::from(vis_x.round() as i32 - geo_offset.x),
                f64::from(vis_y.round() as i32 - geo_offset.y),
            )
                .into();
            let rel: Point<f64, Logical> = (px - surface_origin.x, py - surface_origin.y).into();
            if let ManagedWindow::X11(x11) = window {
                return Some((FocusTarget::X11(x11.clone()), surface_origin));
            }
            if let Some((surf, sub_loc)) = under_from_surface_tree(
                &wl_surface,
                rel,
                (0, 0),
                smithay::desktop::WindowSurfaceType::ALL,
            ) {
                let hit_origin: Point<f64, Logical> = (
                    surface_origin.x + f64::from(sub_loc.x),
                    surface_origin.y + f64::from(sub_loc.y),
                )
                    .into();
                return Some((FocusTarget::Wayland(surf), hit_origin));
            }
            return Some((FocusTarget::Wayland(wl_surface), surface_origin));
        }

        // 5. Bottom and Background shell panels sit behind managed windows.
        self.shell_panel_under_pointer_in_layers(
            panel_layer_rank(PanelLayer::Background),
            panel_layer_rank(PanelLayer::Bottom),
        )
    }

    fn popup_surface_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        let px = self.pointer_location.x;
        let py = self.pointer_location.y;

        // 1. Check X11 override-redirect windows (Steam dropdowns, tooltips, menus) topmost-first.
        for or_win in self.override_redirect_windows.iter().rev() {
            if or_win.wl_surface().is_none() {
                continue;
            }
            let geo = or_win.geometry();
            if px >= f64::from(geo.loc.x)
                && py >= f64::from(geo.loc.y)
                && px < f64::from(geo.loc.x + geo.size.w.max(1))
                && py < f64::from(geo.loc.y + geo.size.h.max(1))
            {
                let origin: Point<f64, Logical> =
                    (f64::from(geo.loc.x), f64::from(geo.loc.y)).into();
                return Some((FocusTarget::X11(or_win.clone()), origin));
            }
        }

        // 2. Check native Wayland xdg_popup trees front-to-back.
        let mut ordered: Vec<(WindowId, WindowPose)> = self
            .core
            .windows_back_to_front()
            .into_iter()
            .map(|w| (w.id, self.visual_pose(w.id).unwrap_or(w.desired_pose)))
            .collect();
        ordered.sort_by_key(|(id, pose)| (pose.z_index, *id));
        ordered.reverse();

        for (win_id, pose) in ordered {
            let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&win_id) else {
                continue;
            };
            let win_origin_x = pose.rect.x.round() as i32;
            let win_origin_y = pose.rect.y.round() as i32;

            // Collect popups and check topmost (last) first for nested submenus.
            let popups: Vec<_> = PopupManager::popups_for_surface(toplevel.wl_surface()).collect();
            for (popup, popup_loc) in popups.into_iter().rev() {
                let popup_geo_loc = popup.geometry().loc;
                let popup_origin: Point<f64, Logical> = (
                    f64::from(win_origin_x + popup_loc.x - popup_geo_loc.x),
                    f64::from(win_origin_y + popup_loc.y - popup_geo_loc.y),
                )
                    .into();
                let rel: Point<f64, Logical> = (px - popup_origin.x, py - popup_origin.y).into();
                if let Some((surf, sub_loc)) = under_from_surface_tree(
                    popup.wl_surface(),
                    rel,
                    (0, 0),
                    smithay::desktop::WindowSurfaceType::ALL,
                ) {
                    let hit_origin: Point<f64, Logical> = (
                        popup_origin.x + f64::from(sub_loc.x),
                        popup_origin.y + f64::from(sub_loc.y),
                    )
                        .into();
                    return Some((FocusTarget::Wayland(surf), hit_origin));
                }
            }
        }
        None
    }

    fn popup_parent_toplevel_origin(&self, popup: &PopupKind) -> Point<i32, Logical> {
        let Ok(root) = find_popup_root_surface(popup) else {
            return (0, 0).into();
        };
        let Some(&win_id) = self.surface_to_window.get(&root.id()) else {
            return (0, 0).into();
        };
        let Some(pose) = self.visual_pose(win_id) else {
            return (0, 0).into();
        };
        (pose.rect.x.round() as i32, pose.rect.y.round() as i32).into()
    }

    fn unconstrain_popup(&self, surface: &PopupSurface, positioner: PositionerState) {
        let popup = PopupKind::Xdg(surface.clone());
        let parent_origin = self.popup_parent_toplevel_origin(&popup);
        let out = self.core.output_size();
        let top = if self.core.has_active_fullscreen() {
            0
        } else {
            self.core.top_inset()
        };
        let target = Rectangle::new(
            (-parent_origin.x, top - parent_origin.y).into(),
            (out.width.max(1), (out.height - top).max(1)).into(),
        );
        let unconstrained = positioner.get_unconstrained_geometry(target);
        surface.with_pending_state(|state| {
            state.geometry = unconstrained;
            state.positioner = positioner;
        });
    }
}

fn send_frames_surface_tree(surface: &WlSurface, time: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            for callback in states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(time);
            }
        },
        |_, _, &()| true,
    );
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
        let _ = add_pre_commit_hook::<Self, _>(surface, |_state, _dh, surface| {
            with_states(surface, |states| {
                let kind = {
                    let mut cached = states.cached_state.get::<SurfaceAttributes>();
                    match cached.pending().buffer.as_ref() {
                        Some(BufferAssignment::NewBuffer(_)) => PendingBufferCommitKind::NewBuffer,
                        Some(BufferAssignment::Removed) => PendingBufferCommitKind::Removed,
                        None => PendingBufferCommitKind::None,
                    }
                };
                states
                    .data_map
                    .insert_if_missing_threadsafe(PendingCommitBufferFlag::default);
                if let Some(flag) = states.data_map.get::<PendingCommitBufferFlag>() {
                    let mut guard = flag
                        .kind
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *guard = kind;
                }
            });
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.needs_redraw = true;
        // Read committed logical buffer dimensions, attached buffer, and surface delta BEFORE
        // `on_commit_buffer_handler` takes the buffer assignment out of `SurfaceAttributes`.
        let (committed_size, committed_buffer, commit_buffer_kind, buffer_delta) =
            with_states(surface, |states| {
                let commit_kind = states
                    .data_map
                    .get::<PendingCommitBufferFlag>()
                    .map(|flag| {
                        let mut guard = flag
                            .kind
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        std::mem::take(&mut *guard)
                    })
                    .unwrap_or(PendingBufferCommitKind::None);

                let mut guard = states.cached_state.get::<SurfaceAttributes>();
                let attrs = guard.current();
                let scale = attrs.buffer_scale.max(1);
                let (size, buffer) = match attrs.buffer.as_ref() {
                    Some(BufferAssignment::NewBuffer(buf)) => {
                        let size = if buf.is_alive() {
                            smithay::backend::renderer::buffer_dimensions(buf).map(|dims| {
                                Size::new((dims.w / scale).max(1), (dims.h / scale).max(1))
                            })
                        } else {
                            None
                        };
                        let newly_attached = (commit_kind == PendingBufferCommitKind::NewBuffer)
                            .then(|| buf.clone());
                        (size, newly_attached)
                    }
                    Some(BufferAssignment::Removed) | None => (None, None),
                };
                (size, buffer, commit_kind, attrs.buffer_delta)
            });

        match commit_buffer_kind {
            PendingBufferCommitKind::NewBuffer => {
                if let Some(ref buf) = committed_buffer {
                    let _ = self.client_buffer_id(buf);
                }
                let _ = snapshot_surface_sync_points(surface, !self.track_renderer_buffers);
            }
            PendingBufferCommitKind::Removed => {
                clear_surface_sync_points(surface);
            }
            PendingBufferCommitKind::None => {}
        }

        if let Some(delta) = buffer_delta
            && let Some(ref mut dnd_icon) = self.dnd_icon
            && dnd_icon.surface == *surface
        {
            dnd_icon.offset += delta;
        }

        if self.track_renderer_buffers {
            on_commit_buffer_handler::<Self>(surface);
        }

        // Notify PopupManager of popup surface commits and ensure initial configure is sent.
        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(ref popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
            && let Err(err) = popup.send_configure()
        {
            warn!(error = %err, "failed to send initial xdg_popup configure on commit");
        }

        let Some(&win_id) = self.surface_to_window.get(&surface.id()) else {
            return;
        };

        // Ensure newly created Wayland toplevels receive an initial configure if not yet sent.
        if let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&win_id)
            && !toplevel.is_initial_configure_sent()
        {
            toplevel.send_configure();
        }

        if let Some(size) = committed_size {
            self.dispatch(Action::WindowCommittedSize { id: win_id, size });
        }
    }
}

impl BufferHandler for KylverState {
    fn buffer_destroyed(&mut self, buffer: &wl_buffer::WlBuffer) {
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
        _dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        if notifier.successful::<Self>().is_err() {
            debug!("client disconnected before dmabuf import confirmation");
        }
    }
}

impl OutputHandler for KylverState {}

impl XdgShellHandler for KylverState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let id = self.core.allocate_window_id();
        let wl_surface = surface.wl_surface().clone();
        let wl_id = wl_surface.id();
        self.output.enter(&wl_surface);
        self.windows.insert(id, ManagedWindow::Wayland(surface));
        self.surface_to_window.insert(wl_id, id);
        info!(?id, "new xdg_toplevel");
        self.dispatch(Action::WindowAdded { id });
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let wl_id = surface.wl_surface().id();
        if let Some(id) = self.surface_to_window.remove(&wl_id) {
            self.windows.remove(&id);
            info!(?id, "xdg_toplevel destroyed");
            self.dispatch(Action::WindowRemoved { id });
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.output.enter(surface.wl_surface());
        self.unconstrain_popup(&surface, positioner);
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface.clone())) {
            warn!(error = %err, "failed to track xdg_popup");
        }
        if let Err(err) = surface.send_configure() {
            warn!(error = %err, "failed to configure xdg_popup");
        }
        self.needs_redraw = true;
    }

    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.popups.cleanup();
        self.needs_redraw = true;
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        let kind = PopupKind::Xdg(surface);
        let Ok(root_surface) = find_popup_root_surface(&kind) else {
            return;
        };
        match self
            .popups
            .grab_popup(FocusTarget::Wayland(root_surface), kind, &seat, serial)
        {
            Ok(mut grab) => {
                if self.shell.exclusive_keyboard_surface().is_none()
                    && let Some(keyboard) = seat.get_keyboard()
                {
                    if keyboard.is_grabbed()
                        && !(keyboard.has_grab(serial)
                            || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
                    {
                        grab.ungrab(PopupUngrabStrategy::All);
                        return;
                    }
                    keyboard.set_focus(self, grab.current_grab(), serial);
                    keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
                }
                if let Some(pointer) = seat.get_pointer() {
                    if pointer.is_grabbed()
                        && !(pointer.has_grab(serial)
                            || pointer.has_grab(grab.previous_serial().unwrap_or(serial)))
                    {
                        grab.ungrab(PopupUngrabStrategy::All);
                        return;
                    }
                    pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
                }
            }
            Err(err) => {
                debug!(?err, "denied xdg_popup grab");
            }
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.unconstrain_popup(&surface, positioner);
        surface.send_repositioned(token);
        if let Err(err) = surface.send_configure() {
            warn!(error = %err, "failed to configure repositioned xdg_popup");
        }
        self.needs_redraw = true;
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial) {
        if let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            self.dispatch(Action::BeginMove {
                window: id,
                pointer,
            });
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        surface.send_configure();
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        surface.send_configure();
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<wl_output::WlOutput>,
    ) {
        if let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(&id) = self.surface_to_window.get(&surface.wl_surface().id()) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: false,
            });
        }
    }

    fn title_changed(&mut self, _surface: ToplevelSurface) {
        self.push_shell_state_snapshot();
    }

    fn app_id_changed(&mut self, _surface: ToplevelSurface) {
        self.push_shell_state_snapshot();
    }
}

impl XdgDecorationHandler for KylverState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }
}

impl SeatHandler for KylverState {
    type KeyboardFocus = FocusTarget;
    type PointerFocus = FocusTarget;
    type TouchFocus = FocusTarget;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&FocusTarget>) {
        let client = focused
            .and_then(WaylandFocus::wl_surface)
            .and_then(|s| self.display_handle.get_client(s.id()).ok());
        set_data_device_focus(&self.display_handle, seat, client.clone());
        set_primary_focus(&self.display_handle, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.needs_redraw = true;
    }
}

impl TabletSeatHandler for KylverState {}

impl FractionalScaleHandler for KylverState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        with_states(&surface, |states| {
            with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(1.0);
            });
        });
    }
}

impl XdgActivationHandler for KylverState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        _token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if let Some(&id) = self.surface_to_window.get(&surface.id()) {
            if let Some(win) = self.core.window(id) {
                let ws = win.workspace;
                if ws != self.core.active_workspace() {
                    self.dispatch(Action::SwitchWorkspace(ws));
                }
            }
            self.dispatch(Action::FocusWindow { id });
        }
    }
}

impl SelectionHandler for KylverState {
    type SelectionUserData = Option<XwmId>;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if let Some(xwm) = self.xwm.as_mut() {
            if let Some(source) = source {
                if let Err(err) = xwm.new_selection(ty, Some(source.mime_types())) {
                    debug!(?ty, error = %err, "failed to advertise Wayland selection to X11");
                }
            } else if let Err(err) = xwm.new_selection(ty, None) {
                debug!(?ty, error = %err, "failed to clear X11 selection");
            }
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if user_data.is_some()
            && let (Some(xwm), Some(loop_handle)) =
                (self.xwm.as_mut(), self.xwayland_loop_handle.as_ref())
            && let Err(err) = xwm.send_selection(ty, mime_type, fd, loop_handle.clone())
        {
            debug!(?ty, error = %err, "failed to forward X11 selection to Wayland");
        }
    }
}

impl DataDeviceHandler for KylverState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }

    fn action_choice(&mut self, available: DndAction, preferred: DndAction) -> DndAction {
        if self.modifiers.ctrl && available.contains(DndAction::Copy) {
            return DndAction::Copy;
        }
        if self.modifiers.shift && available.contains(DndAction::Move) {
            return DndAction::Move;
        }
        default_action_chooser(available, preferred)
    }
}

impl PrimarySelectionHandler for KylverState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl ClientDndGrabHandler for KylverState {
    fn started(
        &mut self,
        _source: Option<WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        self.deactivate_pointer_constraint();
        self.dnd_active = true;
        self.dnd_icon = icon.map(|surface| {
            self.output.enter(&surface);
            DndIcon {
                surface,
                offset: (0, 0).into(),
            }
        });
        self.needs_redraw = true;
        debug!(
            has_icon = self.dnd_icon.is_some(),
            "started Wayland DnD grab"
        );
    }

    fn dropped(&mut self, _target: Option<WlSurface>, validated: bool, _seat: Seat<Self>) {
        self.dnd_active = false;
        self.dnd_icon = None;
        self.needs_redraw = true;
        debug!(validated, "finished Wayland DnD grab");
    }
}

impl ServerDndGrabHandler for KylverState {
    fn send(&mut self, _mime_type: String, _fd: OwnedFd, _seat: Seat<Self>) {}
}

impl PointerConstraintsHandler for KylverState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        // If the pointer hasn't moved since this window mapped, enter the surface under the
        // current cursor so FPS pointer lock activates immediately without requiring a mouse jiggle.
        let currently_focused = pointer
            .current_focus()
            .and_then(|f| f.wl_surface().map(std::borrow::Cow::into_owned))
            .is_some_and(|wl| wl == *surface);

        if !currently_focused
            && let Some((target, origin)) = self.surface_under_pointer()
            && target.wl_surface().is_some_and(|wl| wl.as_ref() == surface)
        {
            let serial = SERIAL_COUNTER.next_serial();
            let ptr = self.pointer.clone();
            ptr.motion(
                self,
                Some((target, origin)),
                &MotionEvent {
                    location: self.pointer_location,
                    serial,
                    time: u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX),
                },
            );
            ptr.frame(self);
        }

        let focused_now = pointer
            .current_focus()
            .and_then(|f| f.wl_surface().map(std::borrow::Cow::into_owned))
            .is_some_and(|wl| wl == *surface);

        if focused_now {
            let origin = self
                .surface_bounds_for_wl(surface)
                .map(|r| r.loc)
                .unwrap_or_default();
            let local = self.pointer_location - origin;
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(c) = constraint
                    && !c.is_active()
                    && c.region()
                        .is_none_or(|region| region.contains(local.to_i32_round()))
                {
                    c.activate();
                }
            });
            self.needs_redraw = true;
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let active = with_pointer_constraint(surface, pointer, |constraint| {
            constraint.is_some_and(|c| c.is_active())
        });
        if active && let Some(bounds) = self.surface_bounds_for_wl(surface) {
            self.pointer_location = self.clamp_pointer(bounds.loc + location);
            self.needs_redraw = true;
        }
    }
}

delegate_compositor!(KylverState);
delegate_shm!(KylverState);
delegate_dmabuf!(KylverState);
delegate_drm_syncobj!(KylverState);
delegate_output!(KylverState);
delegate_xdg_shell!(KylverState);
delegate_xdg_decoration!(KylverState);
delegate_seat!(KylverState);
delegate_data_device!(KylverState);
delegate_primary_selection!(KylverState);
delegate_viewporter!(KylverState);
delegate_single_pixel_buffer!(KylverState);
delegate_fractional_scale!(KylverState);
delegate_xdg_activation!(KylverState);
delegate_cursor_shape!(KylverState);
delegate_relative_pointer!(KylverState);
delegate_pointer_constraints!(KylverState);
delegate_xwayland_shell!(KylverState);
delegate_xwayland_keyboard_grab!(KylverState);

/// Returns the client-declared `xdg_surface::set_window_geometry` top-left offset (used to align
/// CSD-shadowed clients like Chromium/GTK4 flush against compositor borders and popups).
#[must_use]
pub fn window_geometry_offset(surface: &WlSurface) -> Point<i32, Logical> {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
            .map(|geo| geo.loc)
            .unwrap_or_default()
    })
}

/// Decodes XKB `XF86_Switch_VT_1..=XF86_Switch_VT_12` keysyms (`Ctrl+Alt+F1..F12`) into Linux
/// virtual terminal numbers `1..=12`.
#[must_use]
pub const fn vt_switch_target(raw_keysym: u32) -> Option<i32> {
    const XF86_SWITCH_VT_1: u32 = 0x1008_fe01;
    const XF86_SWITCH_VT_12: u32 = 0x1008_fe0c;
    if raw_keysym >= XF86_SWITCH_VT_1 && raw_keysym <= XF86_SWITCH_VT_12 {
        Some((raw_keysym - XF86_SWITCH_VT_1 + 1) as i32)
    } else {
        None
    }
}

fn managed_window_metadata(window: &ManagedWindow) -> (String, String) {
    match window {
        ManagedWindow::Wayland(toplevel) => with_states(toplevel.wl_surface(), |states| {
            let data = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|mutex| mutex.lock().ok());
            (
                data.as_ref()
                    .and_then(|d| d.app_id.clone())
                    .unwrap_or_default(),
                data.as_ref()
                    .and_then(|d| d.title.clone())
                    .unwrap_or_default(),
            )
        }),
        ManagedWindow::X11(x11) => (x11.class(), x11.title()),
    }
}
